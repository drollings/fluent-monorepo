//! Draft-rung contract: validity, budget, and transport break.

use super::{GenerativeEndpoint, MODEL_DRAFT_ATTEMPTS, parse_draft_fence, run_model_draft_rung};

#[test]
fn draft_budgets_scale_with_file_size() {
    // Timeout: the configured value is a floor for interactive use;
    // whole-file output legitimately runs minutes, so the rung scales
    // up and never silently overrides a generous config down.
    let small = super::draft_timeout(100, std::time::Duration::from_secs(30));
    assert!(small >= std::time::Duration::from_secs(30));
    let big = super::draft_timeout(40_000, std::time::Duration::from_secs(30));
    assert!(big > small, "larger files get more room: {big:?}");
    let generous = super::draft_timeout(100, std::time::Duration::from_mins(15));
    assert_eq!(generous, std::time::Duration::from_mins(15));
    // Output budget: the whole fixed file must fit; floor preserves
    // small-file behavior, ceiling respects the model window.
    assert_eq!(super::draft_max_tokens(100), 8192);
    assert!(super::draft_max_tokens(40_000) > 8192);
    assert!(super::draft_max_tokens(1_000_000) <= 32768);
}

#[test]
fn gate_suffix_present() {
    let long = "x".repeat(3000);
    let capped = super::capped_gate_output(&long);
    assert!(capped.ends_with("… [truncated]"), "marker kept: {capped}");
    assert!(capped.len() < long.len());
    assert_eq!(super::capped_gate_output("oops"), "oops");
    assert_eq!(super::capped_gate_output("  hi  "), "hi");
}

#[test]
fn invalid_draft_exhausts_budget() {
    // A fenceless answer classifies as an invalid draft (no model needed).
    assert!(parse_draft_fence("no fence here").is_none());
    assert!(parse_draft_fence("```rust\nfn f() {}\n```").is_some());
    // The attempt budget is positive by construction (zero means one try).
    assert!(MODEL_DRAFT_ATTEMPTS.max(1) >= 1);

    // Transport failure retries with backoff inside the attempt
    // budget instead of failing on one strike: reachability is
    // transient (dropped keep-alive, router hiccup, model loading),
    // while the budget still bounds the walk.
    let dir = std::env::temp_dir().join(format!("split-m0-waves-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch");
    let file = dir.join("input.rs");
    std::fs::write(&file, "pub fn f() {}\n").expect("write");
    let endpoint = GenerativeEndpoint {
        enabled: true,
        base_url: "http://127.0.0.1:1".to_string(),
        model: "unreachable".to_string(),
        timeout: std::time::Duration::from_secs(2),
        max_chars: crate::waves::DEFAULT_MAX_DRAFT_INPUT_CHARS,
    };
    let report = run_model_draft_rung(&[(file.clone(), "reason".to_string())], &endpoint);
    assert_eq!(
        report.attempted,
        MODEL_DRAFT_ATTEMPTS.max(1) as usize,
        "transport retries spend the budget"
    );
    assert_eq!(report.failed, 1);
    assert!(report.failures[0].1.contains("model unreachable"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn disabled_endpoint_skips_without_attempts() {
    let report = run_model_draft_rung(
        &[(std::path::PathBuf::from("missing.rs"), "reason".to_string())],
        &GenerativeEndpoint::default(),
    );
    assert_eq!(report.skipped, 1);
    assert_eq!(report.attempted, 0);
    assert_eq!(report.failed, 0);
}

#[test]
fn fence_predicate_classifies_labeled_fixture() {
    // Calibration fixture for the draft-validity predicate: fence
    // presence is producer compliance (confidence axis); language and
    // compilability are judged downstream by apply_draft (task-value).
    // Labeled valid: rust fence, bare fence, fence with prose around.
    for valid in [
        "```rust\nfn f() {}\n```",
        "here:\n```rust\nfn f() {}\n```\ndone",
        "```\nfn f() {}\n```",
        "```python\nprint(1)\n```",
    ] {
        assert!(
            super::parse_draft_fence(valid).is_some(),
            "valid: {valid:?}"
        );
    }
    // Labeled invalid: no fence, empty body, unclosed fence.
    for invalid in [
        "no fence here",
        "",
        "```rust\nfn f() {}\n",
        "```rust\n```",
        "```rust\n   \n```",
    ] {
        assert!(
            super::parse_draft_fence(invalid).is_none(),
            "invalid: {invalid:?}"
        );
    }
}
