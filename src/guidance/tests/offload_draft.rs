use super::DEFAULT_MAX_ATTEMPTS;
use super::{apply_draft, is_test_path, ApplyTool, ApplyVerdict, TriageClass};
use fluent_wvr_testutil::tempdir;

// Generative drafts land only through policy gates: an auto-applicable
// class, a non-test target, and the narrow gate green. The gate certifies;
// the draft never does. Test targets and abstentions are refused before
// anything is staged, and nothing here can commit.

const DRIFTED: &str = "pub fn messy( x : u32 ) -> u32 {\n    x   +   1\n}\n";
const FORMATTED: &str = "pub fn messy(x: u32) -> u32 {\n    x + 1\n}\n";

#[test]
fn draft_with_green_gate_is_kept() {
    let dir = tempdir();
    let file = dir.path().join("src.rs");
    std::fs::write(&file, DRIFTED).expect("write");
    let report = apply_draft(
        &file,
        TriageClass::Formatting,
        FORMATTED,
        &["true".to_string()],
        DEFAULT_MAX_ATTEMPTS,
    )
    .expect("draft applies");
    assert_eq!(report.verdict, ApplyVerdict::Kept);
    assert!(report.changed);
    assert_eq!(std::fs::read_to_string(&file).expect("read"), FORMATTED);
}

#[test]
fn draft_with_red_gate_is_reverted() {
    let dir = tempdir();
    let file = dir.path().join("src.rs");
    std::fs::write(&file, DRIFTED).expect("write");
    let report = apply_draft(
        &file,
        TriageClass::ClippyFix,
        FORMATTED,
        &["false".to_string()],
        DEFAULT_MAX_ATTEMPTS,
    )
    .expect("draft reports");
    assert_eq!(report.verdict, ApplyVerdict::Reverted);
    assert_eq!(report.attempts_used, DEFAULT_MAX_ATTEMPTS);
    assert_eq!(std::fs::read_to_string(&file).expect("read"), DRIFTED);
}

#[test]
fn test_target_draft_is_refused_untouched() {
    let dir = tempdir();
    let tests = dir.path().join("tests");
    std::fs::create_dir(&tests).expect("mkdir");
    let file = tests.join("target.rs");
    std::fs::write(&file, DRIFTED).expect("write");
    let err = apply_draft(
        &file,
        TriageClass::Formatting,
        FORMATTED,
        &["true".to_string()],
        DEFAULT_MAX_ATTEMPTS,
    )
    .expect_err("test targets are refused");
    assert!(err.to_string().contains("test"), "{err}");
    assert_eq!(std::fs::read_to_string(&file).expect("read"), DRIFTED);
}

#[test]
fn abstained_class_draft_is_refused_untouched() {
    let dir = tempdir();
    let file = dir.path().join("src.rs");
    std::fs::write(&file, DRIFTED).expect("write");
    let _err = apply_draft(
        &file,
        TriageClass::Manual,
        FORMATTED,
        &["true".to_string()],
        DEFAULT_MAX_ATTEMPTS,
    )
    .expect_err("abstentions never apply");
    assert_eq!(std::fs::read_to_string(&file).expect("read"), DRIFTED);
}

#[test]
fn identical_draft_is_unchanged() {
    let dir = tempdir();
    let file = dir.path().join("src.rs");
    std::fs::write(&file, FORMATTED).expect("write");
    let report = apply_draft(
        &file,
        TriageClass::Formatting,
        FORMATTED,
        &["true".to_string()],
        DEFAULT_MAX_ATTEMPTS,
    )
    .expect("draft reports");
    assert_eq!(report.verdict, ApplyVerdict::Unchanged);
    assert!(!report.changed);
}

#[test]
fn test_path_heuristic_names_guarded_shapes() {
    use std::path::Path;
    assert!(is_test_path(Path::new("src/tests/foo.rs")));
    assert!(is_test_path(Path::new("src/testing/foo.rs")));
    assert!(is_test_path(Path::new("src/e2e/login.rs")));
    assert!(is_test_path(Path::new("src/test_foo.rs")));
    assert!(is_test_path(Path::new("src/foo_test.rs")));
    assert!(is_test_path(Path::new("src/foo_tests.rs")));
    assert!(!is_test_path(Path::new("src/foo.rs")));
    assert!(!is_test_path(Path::new("src/latest.rs")));
    assert!(!is_test_path(Path::new("src/contest.rs")));
}

#[test]
fn tool_names_match_allowlist() {
    assert_eq!(ApplyTool::Rustfmt.name(), "rustfmt");
}

#[test]
fn draft_verify_argv_checks_only_the_named_file_as_2021() {
    // Regression: the draft gate once ran bare `rustfmt --check`, which
    // defaults to edition 2015 and resolves child modules — any crate
    // with `mod` plus post-2015 syntax (e.g. `async move`) failed the
    // gate even for a perfectly formatted draft. The shared argv must
    // pin edition 2021 and skip children, matching the scratch
    // formatter's shape.
    let argv = crate::gates::rustfmt_check_argv("src/lib.rs");
    assert_eq!(
        argv,
        vec![
            "rustfmt".to_string(),
            "--edition".to_string(),
            "2021".to_string(),
            "--config".to_string(),
            "skip_children=true".to_string(),
            "--check".to_string(),
            "src/lib.rs".to_string(),
        ]
    );
}

#[test]
fn draft_beside_async_sibling_module_is_kept() {
    // End-to-end of the regression above: lib.rs declares a child
    // module using `async move`; the formatted draft must verify green
    // because the gate checks only the named file, as edition 2021.
    let dir = tempdir();
    std::fs::write(
        dir.path().join("lib.rs"),
        "pub mod coordinator;\npub fn messy( x : u32 ) -> u32 {\n    x   +   1\n}\n",
    )
    .expect("write lib");
    std::fs::write(
        dir.path().join("coordinator.rs"),
        "pub async fn run() {\n    let _f = Box::pin(async move {\n        1\n    });\n}\n",
    )
    .expect("write sibling");
    let file = dir.path().join("lib.rs");
    let verify = crate::gates::rustfmt_check_argv(&file.to_string_lossy());
    let report = apply_draft(
        &file,
        TriageClass::Formatting,
        "pub mod coordinator;\npub fn messy(x: u32) -> u32 {\n    x + 1\n}\n",
        &verify,
        DEFAULT_MAX_ATTEMPTS,
    )
    .expect("draft applies");
    assert_eq!(report.verdict, ApplyVerdict::Kept);
}
