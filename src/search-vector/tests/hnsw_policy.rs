use crate::hnsw::{AdaptiveHnsw, DEFAULT_HNSW_THRESHOLD, Dispatch};

#[test]
fn corpus_constructors_pin_pre_calibration_threshold() {
    // Both corpora share the default until the calibration sweep
    // measures each crossover separately; the names are the hook.
    assert_eq!(AdaptiveHnsw::for_nodes().threshold, DEFAULT_HNSW_THRESHOLD);
    assert_eq!(
        AdaptiveHnsw::for_fragments().threshold,
        DEFAULT_HNSW_THRESHOLD
    );
}

#[test]
fn policy_instances_are_independent_values() {
    // No global: two instances with different thresholds dispatch
    // differently at the same corpus size.
    let small = AdaptiveHnsw::new(10);
    let large = AdaptiveHnsw::new(20);
    assert!(small.should_use_built(15));
    assert!(!large.should_use_built(15));
}

#[test]
fn detailed_verdict_covers_boundary_and_drift() {
    let policy = AdaptiveHnsw::default();
    let t = policy.threshold;
    // Unbuilt: nothing stale to verify, even with drift set.
    assert_eq!(
        policy.dispatch_detailed(false, 0, false),
        Dispatch::BruteForce
    );
    assert_eq!(
        policy.dispatch_detailed(false, t + 1, false),
        Dispatch::BruteForce
    );
    assert_eq!(
        policy.dispatch_detailed(false, t + 1, true),
        Dispatch::BruteForce
    );
    // Built: strict `>` boundary, drift forcing verify.
    assert_eq!(
        policy.dispatch_detailed(true, 0, false),
        Dispatch::BruteForce
    );
    assert_eq!(
        policy.dispatch_detailed(true, t, false),
        Dispatch::BruteForce
    );
    assert_eq!(policy.dispatch_detailed(true, t + 1, false), Dispatch::Hnsw);
    assert_eq!(
        policy.dispatch_detailed(true, t + 1, true),
        Dispatch::VerifyRequired
    );
    assert_eq!(
        policy.dispatch_detailed(true, t, true),
        Dispatch::VerifyRequired
    );
}

#[test]
fn bool_dispatch_delegates_to_detailed_without_drift() {
    // Exhaustive over the (built, size, drift) grid: the bool is exactly
    // "detailed-without-drift says Hnsw" — no second policy.
    let policy = AdaptiveHnsw::new(3);
    for built in [false, true] {
        for len in 0..6 {
            assert_eq!(
                policy.dispatch(built, len),
                matches!(policy.dispatch_detailed(built, len, false), Dispatch::Hnsw),
                "built={built} len={len}"
            );
        }
    }
}
