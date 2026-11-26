//! Scorecard contract tests: ratchet semantics, baseline discipline,
//! render shape. Included via `#[path]` forwarder, per repo convention.
//! Hermetic: pure values in, verdicts out. No I/O, no model.

use super::scorecard::*;

fn measured(name: &str, value: f64, higher_is_better: bool) -> Measured {
    Measured {
        name: name.to_string(),
        value,
        repro: "repro".to_string(),
        higher_is_better,
    }
}

fn baseline_with(entries: &[(&str, f64, f64, f64)]) -> Baseline {
    // (name, approved, tolerance, bound).
    let mut base = Baseline::default();
    for (name, approved, tol, bound) in entries {
        base.metrics.insert((*name).to_string(), *approved);
        base.tolerances.insert((*name).to_string(), *tol);
        base.bounds.insert((*name).to_string(), *bound);
    }
    base
}

#[test]
fn at_or_above_baseline_passes() {
    let card = score_metrics(
        &[measured("m", 0.6, true)],
        &Some(baseline_with(&[("m", 0.5, 0.0, 0.0)])),
    );
    assert_eq!(card.exit_code, 0);
    assert_eq!(card.lines[0].status, MetricStatus::Pass);
}

#[test]
fn below_bound_is_a_violation() {
    let card = score_metrics(
        &[measured("m", 0.4, true)],
        &Some(baseline_with(&[("m", 0.5, 0.0, 0.5)])),
    );
    assert_eq!(card.exit_code, 2);
    assert_eq!(card.lines[0].status, MetricStatus::Violation);
    assert_eq!(card.regressions.len(), 1);
}

#[test]
fn tolerance_absorbs_noise() {
    let card = score_metrics(
        &[measured("m", 0.49, true)],
        &Some(baseline_with(&[("m", 0.5, 0.02, 0.0)])),
    );
    assert_eq!(card.exit_code, 0);
}

#[test]
fn lower_is_better_inverts() {
    let better = score_metrics(
        &[measured("ms", 90.0, false)],
        &Some(baseline_with(&[("ms", 100.0, 0.0, 150.0)])),
    );
    assert_eq!(better.lines[0].status, MetricStatus::Pass);
    let worse = score_metrics(
        &[measured("ms", 160.0, false)],
        &Some(baseline_with(&[("ms", 100.0, 0.0, 150.0)])),
    );
    assert_eq!(worse.exit_code, 2);
}

#[test]
fn missing_baseline_reports_no_baseline_never_violation() {
    let card = score_metrics(&[measured("new", 1.0, true)], &None);
    assert_eq!(card.exit_code, 0);
    assert_eq!(card.lines[0].status, MetricStatus::NoBaseline);
}

#[test]
fn update_requires_a_reason() {
    let mut base = Baseline::default();
    let err = apply_baseline_update(&mut base, "", &[measured("m", 1.0, true)], "2026-01-01");
    assert!(err.is_err(), "empty reason must be refused");
    assert!(base.metrics.is_empty(), "refused update writes nothing");
}

#[test]
fn update_records_history_and_replays() {
    let mut base = Baseline::default();
    apply_baseline_update(
        &mut base,
        "floor",
        &[measured("m", 0.5, true)],
        "2026-01-01",
    )
    .expect("reasoned update applies");
    assert_eq!(base.history.len(), 1);
    assert!(baseline_replays(&base), "fresh update must replay");
    base.metrics.insert("m".to_string(), 0.9);
    assert!(!baseline_replays(&base), "hand edit must break replay");
}

#[test]
fn render_names_every_metric() {
    let card = score_metrics(
        &[measured("alpha", 1.0, true), measured("beta", 2.0, false)],
        &None,
    );
    let text = render_human(&card);
    assert!(text.contains("alpha") && text.contains("beta"));
    let parsed: serde_json::Value =
        serde_json::from_str(&render_json(&card)).expect("json renders");
    assert_eq!(parsed["lines"].as_array().unwrap().len(), 2);
}

#[test]
fn no_mutation_without_reason_even_on_clean_tree() {
    let before = Baseline::default();
    let mut base = before.clone();
    let _ = apply_baseline_update(&mut base, "   ", &[measured("m", 1.0, true)], "2026-01-01");
    assert_eq!(
        base.metrics, before.metrics,
        "blank reason is still a refusal"
    );
}

#[test]
fn bounds_update_moves_absolute_bars_with_reason() {
    let mut base = Baseline::default();
    apply_baseline_update(
        &mut base,
        "floor",
        &[measured("m", 0.0, true)],
        "2026-01-01",
    )
    .expect("metrics update applies");
    let err = apply_bounds_update(
        &mut base,
        "",
        &[measured("m", 0.0, true)],
        &std::collections::HashMap::new(),
        "2026-01-01",
    );
    assert!(err.is_err(), "empty reason must be refused");
    assert!(
        !base.bounds.contains_key("m"),
        "refused update writes nothing"
    );
    apply_bounds_update(
        &mut base,
        "reality",
        &[measured("m", 0.0, true)],
        &std::collections::HashMap::new(),
        "2026-01-01",
    )
    .expect("reasoned bounds update applies");
    assert!((base.bounds["m"] - 0.0).abs() < f64::EPSILON);
    assert!(baseline_replays(&base), "bounds update must replay");
}

#[test]
fn bounds_update_unblocks_a_stale_absolute_floor() {
    let mut base = Baseline::default();
    apply_baseline_update(
        &mut base,
        "floor",
        &[measured("m", 1.0, true)],
        "2026-01-01",
    )
    .expect("metrics update applies");
    apply_bounds_update(
        &mut base,
        "floor",
        &[measured("m", 1.0, true)],
        &std::collections::HashMap::new(),
        "2026-01-01",
    )
    .expect("bounds update applies");
    apply_baseline_update(
        &mut base,
        "metrics",
        &[measured("m", 0.0, true)],
        "2026-01-01",
    )
    .expect("metrics update applies");
    let stuck = score_metrics(&[measured("m", 0.0, true)], &Some(base.clone()));
    assert_eq!(stuck.exit_code, 2, "stale absolute floor still binds");
    apply_bounds_update(
        &mut base,
        "reality",
        &[measured("m", 0.0, true)],
        &std::collections::HashMap::new(),
        "2026-01-01",
    )
    .expect("bounds update applies");
    let card = score_metrics(&[measured("m", 0.0, true)], &Some(base.clone()));
    assert_eq!(card.exit_code, 0);
    assert!(baseline_replays(&base), "combined updates must replay");
}

#[test]
fn bounds_update_records_the_tolerance_overlay() {
    let mut base = Baseline::default();
    let overlay: std::collections::HashMap<String, f64> =
        [("ms".to_string(), 1.0)].into_iter().collect();
    apply_bounds_update(
        &mut base,
        "band",
        &[measured("ms", 5.0, false)],
        &overlay,
        "2026-01-01",
    )
    .expect("overlay update applies");
    assert!((base.bounds["ms"] - 5.0).abs() < f64::EPSILON);
    assert!((base.tolerances["ms"] - 1.0).abs() < f64::EPSILON);
    assert!(baseline_replays(&base), "overlay update must replay");
    let noisy = score_metrics(&[measured("ms", 5.4, false)], &Some(base));
    assert_eq!(noisy.exit_code, 0, "tolerance absorbs probe noise");
}
