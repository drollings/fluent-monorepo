//! Explicit `--judge` resolution pins: flag-off preserves the
//! config-driven path; flag-on requires a configured role and a
//! model-allowed mode, declining loudly instead of degrading to
//! silent unjudged.

use super::resolve_judge_request;

#[test]
fn flag_off_preserves_config_path() {
    assert_eq!(resolve_judge_request(false, false, false), Ok(false));
    assert_eq!(resolve_judge_request(false, true, true), Ok(false));
}

#[test]
fn flag_on_requires_a_configured_role() {
    let err = resolve_judge_request(true, false, true).expect_err("must decline");
    assert!(
        err.contains("decision backend"),
        "names the missing piece: {err}"
    );
}

#[test]
fn flag_on_requires_a_model_allowed_mode() {
    let err = resolve_judge_request(true, true, false).expect_err("must decline");
    assert!(err.contains("--no-llm"), "names the conflict: {err}");
}

#[test]
fn flag_on_with_role_and_mode_forces_construction() {
    assert_eq!(resolve_judge_request(true, true, true), Ok(true));
}
