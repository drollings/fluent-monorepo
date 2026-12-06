//! Decision types + pure policy tests (tests-first).

use fluent_llm::decision::{
    Decision, DecisionError, ThresholdSet, Verdict, decide_verdict, normalized_inverse_entropy,
};

fn sample_distribution() -> Vec<(String, f64)> {
    // B 0.82, A 0.10, C 0.08 — sums to 1.0.
    vec![
        ("B".to_string(), 0.82),
        ("A".to_string(), 0.10),
        ("C".to_string(), 0.08),
    ]
}

#[test]
fn distribution_sums_to_one() {
    let d = Decision::from_distribution("B", sample_distribution(), "m".to_string(), 1, 12, false)
        .expect("valid distribution");
    let total: f64 = d.distribution.iter().map(|(_, p)| p).sum();
    assert!((total - 1.0).abs() < 1e-9, "total={total}");
}

#[test]
fn confidence_is_top1_and_margin_is_gap() {
    let d = Decision::from_distribution("B", sample_distribution(), "m".to_string(), 1, 12, false)
        .expect("valid");
    assert!((d.confidence - 0.82).abs() < 1e-9);
    assert!((d.margin - 0.72).abs() < 1e-9);
}

#[test]
fn certainty_is_normalized_inverse_entropy() {
    // Peaked distribution: certainty near 1.
    let peaked = Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.97), ("A".to_string(), 0.03)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("valid");
    assert!((0.0..=1.0).contains(&peaked.certainty));
    assert!(peaked.certainty > 0.8, "certainty={}", peaked.certainty);
    // Uniform distribution: certainty 0.
    let flat = Decision::from_distribution(
        "A",
        vec![("A".to_string(), 0.5), ("B".to_string(), 0.5)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("valid");
    assert!(flat.certainty.abs() < 1e-9, "certainty={}", flat.certainty);
    // Single option: fully concentrated by definition, never NaN.
    let single = Decision::from_distribution(
        "A",
        vec![("A".to_string(), 1.0)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("valid");
    assert!((single.certainty - 1.0).abs() < 1e-12);
    // Pure helper agrees with the constructor on the sample distribution.
    let sample =
        Decision::from_distribution("B", sample_distribution(), "m".to_string(), 1, 12, false)
            .expect("valid");
    let masses: Vec<f64> = sample_distribution().iter().map(|(_, p)| *p).collect();
    assert!((sample.certainty - normalized_inverse_entropy(&masses)).abs() < 1e-12);
}

#[test]
fn unknown_label_is_rejected() {
    let err =
        Decision::from_distribution("Z", sample_distribution(), "m".to_string(), 1, 12, false)
            .expect_err("unknown label");
    assert!(matches!(err, DecisionError::Decode(_)));
}

#[test]
fn unavailable_never_converts_to_label() {
    let err = DecisionError::Unavailable("timeout".to_string());
    assert!(err.is_unavailable());
    // No constructor turns an error into a Decision: the type boundary is
    // the guarantee (this asserts the predicate the ladder matches on).
    let verdict_err = matches!(err, DecisionError::Unavailable(_));
    assert!(verdict_err);
}

#[test]
fn thresholds_are_per_point() {
    let d = Decision::from_distribution("B", sample_distribution(), "m".to_string(), 1, 12, false)
        .expect("valid");
    let strict = ThresholdSet {
        act: 0.90,
        review: 0.70,
    };
    let loose = ThresholdSet {
        act: 0.80,
        review: 0.50,
    };
    assert_eq!(decide_verdict(&d, &strict), Verdict::Review);
    assert_eq!(decide_verdict(&d, &loose), Verdict::Act);
}

#[test]
fn low_confidence_escalates() {
    let d = Decision::from_distribution(
        "B",
        vec![
            ("B".to_string(), 0.4),
            ("A".to_string(), 0.35),
            ("C".to_string(), 0.25),
        ],
        "m".to_string(),
        1,
        12,
        false,
    )
    .expect("valid");
    let t = ThresholdSet {
        act: 0.90,
        review: 0.70,
    };
    assert_eq!(decide_verdict(&d, &t), Verdict::Escalate);
}

#[test]
fn degraded_fallback_capped_below_act() {
    // Text fallback with no logprobs: invented 0.5 confidence must never
    // reach Act, even under the loosest valid thresholds.
    let body = serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": "B"}}]
    });
    let d = fluent_llm::decision::decode_choice(&body, &["A", "B"], "m", 1).expect("fallback");
    assert!(d.degraded, "fallback must be marked degraded");
    let loose = ThresholdSet {
        act: 0.5,
        review: 0.5,
    };
    assert_ne!(
        decide_verdict(&d, &loose),
        Verdict::Act,
        "degraded decisions never Act"
    );
}

#[test]
fn noul_verdict_is_directional_in_p_yes() {
    use fluent_llm::decision::{decide_noul_verdict, noul_p_yes};
    let yes = Decision::from_distribution(
        "Yes",
        vec![("Yes".to_string(), 0.95), ("No".to_string(), 0.05)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("yes");
    let no = Decision::from_distribution(
        "No",
        vec![("Yes".to_string(), 0.05), ("No".to_string(), 0.95)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("no");
    assert!((noul_p_yes(&yes).expect("p") - 0.95).abs() < 1e-9);
    assert!((noul_p_yes(&no).expect("p") - 0.05).abs() < 1e-9);
    // Both extremes act — on opposite branches — while the middle reviews.
    assert_eq!(decide_noul_verdict(&yes, 0.9, 0.1), Verdict::Act);
    assert_eq!(decide_noul_verdict(&no, 0.9, 0.1), Verdict::Act);
    let mid = Decision::from_distribution(
        "Yes",
        vec![("Yes".to_string(), 0.51), ("No".to_string(), 0.49)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("mid");
    assert_eq!(decide_noul_verdict(&mid, 0.9, 0.1), Verdict::Review);
    // Exact-boundary behavior: at the threshold counts as firing.
    let edge = Decision::from_distribution(
        "Yes",
        vec![("Yes".to_string(), 0.9), ("No".to_string(), 0.1)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("edge");
    assert_eq!(decide_noul_verdict(&edge, 0.9, 0.1), Verdict::Act);
}

#[test]
fn invalid_thresholds_rejected() {
    assert!(
        ThresholdSet {
            act: 1.5,
            review: 0.5
        }
        .validate()
        .is_err()
    );
    assert!(
        ThresholdSet {
            act: 0.5,
            review: 0.8
        }
        .validate()
        .is_err()
    );
    assert!(
        ThresholdSet {
            act: 0.8,
            review: 0.5
        }
        .validate()
        .is_ok()
    );
}

#[test]
fn old_records_without_certainty_backfill_deterministically() {
    // Pre-certainty JSON loads fail-closed (0.0), then backfills to the
    // deterministic value instead of averaging stale zeros.
    let old = serde_json::json!({
        "label": "B",
        "distribution": [["B", 0.97], ["A", 0.03]],
        "confidence": 0.97,
        "margin": 0.94,
        "degraded": false,
        "model": "m",
        "question_version": 1,
        "latency_ms": 0,
        "cached": false
    });
    let loaded: Decision = serde_json::from_value(old).expect("old record loads");
    assert!(
        loaded.certainty.abs() < 1e-12,
        "fail-closed default, got {}",
        loaded.certainty
    );
    let backfilled = loaded.with_certainty_backfilled();
    assert!(
        backfilled.certainty > 0.8,
        "certainty={}",
        backfilled.certainty
    );
    let fresh = Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.97), ("A".to_string(), 0.03)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("fresh");
    assert!((backfilled.certainty - fresh.certainty).abs() < 1e-12);
    // Already-set values are untouched.
    let untouched = fresh.clone().with_certainty_backfilled();
    assert!((untouched.certainty - fresh.certainty).abs() < 1e-12);
}

#[test]
fn genuine_uniform_zero_is_not_stale() {
    // Uniform distributions legitimately have 0.0 certainty: staleness
    // detection must not flag them as missing.
    let flat = Decision::from_distribution(
        "A",
        vec![("A".to_string(), 0.5), ("B".to_string(), 0.5)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("flat");
    assert!(flat.certainty.abs() < 1e-12);
    assert!(!flat.is_certainty_stale());
    // Peaked old record with 0.0 stored is stale.
    let mut peaked_old = Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.97), ("A".to_string(), 0.03)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("peaked");
    peaked_old.certainty = 0.0;
    assert!(peaked_old.is_certainty_stale());
}

#[test]
fn from_distribution_normalizes_unnormalized_weights() {
    let d = Decision::from_distribution(
        "A",
        vec![("A".to_string(), 2.0), ("B".to_string(), 2.0)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("unnormalized weights normalize");
    let total: f64 = d.distribution.iter().map(|(_, p)| p).sum();
    assert!(
        (total - 1.0).abs() < 1e-12,
        "stored weights sum to 1, got {total}"
    );
    assert!(
        (d.confidence - 0.5).abs() < 1e-12,
        "confidence={}",
        d.confidence
    );
    assert!(
        (d.certainty - 0.0).abs() < 1e-12,
        "certainty={}",
        d.certainty
    );
    assert!((d.margin - 0.0).abs() < 1e-12, "margin={}", d.margin);
}

#[test]
fn decide_verdict_fails_closed_on_invalid_thresholds() {
    let d = Decision::from_distribution(
        "A",
        vec![("A".to_string(), 0.99)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("canned");
    // act < review is invalid: escalate instead of acting on 0.99.
    let bad = ThresholdSet {
        act: 0.5,
        review: 0.9,
    };
    assert_eq!(decide_verdict(&d, &bad), Verdict::Escalate);
    let nan = ThresholdSet {
        act: f64::NAN,
        review: 0.5,
    };
    assert_eq!(decide_verdict(&d, &nan), Verdict::Escalate);
}
