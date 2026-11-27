//! `scorecard` contract tests: ratchet verdicts, baseline-update
//! discipline, hygiene gating, all through the built binary on
//! hermetic fixtures. Included via `[[test]]`, per repo convention.

#[path = "common.rs"]
#[allow(dead_code)]
mod common;

use common::lodestar_bin;
use std::process::Command;

fn scorecard(args: &[&str]) -> std::process::Output {
    Command::new(lodestar_bin())
        .arg("scorecard")
        .args(args)
        .current_dir(std::env::temp_dir())
        .output()
        .expect("spawn lodestar scorecard")
}

fn fixture_run(dir: &std::path::Path, abstain: f64) -> std::path::PathBuf {
    let classes = [
        "identifier",
        "concept",
        "relational",
        "literal",
        "doc-prose",
    ];
    let per_class: serde_json::Map<String, serde_json::Value> = classes
        .iter()
        .map(|c| (c.to_string(), serde_json::json!({"ndcg_at_10": 0.0})))
        .collect();
    let run = serde_json::json!({"metrics": {
        "ndcg_at_10": 0.0,
        "per_class": per_class,
        "control_abstain_rate": abstain,
    }});
    let path = dir.join("run.json");
    std::fs::write(&path, serde_json::to_string(&run).unwrap()).expect("write run");
    path
}

fn fixture_baseline(dir: &std::path::Path, abstain: f64) -> std::path::PathBuf {
    let path = dir.join("baseline.json");
    let base = serde_json::json!({
        "metrics": {"controls.abstain_rate": 1.0, "accuracy.identifier": 0.0, "hygiene.leaks": 0.0},
        "tolerances": {"controls.abstain_rate": 0.0, "accuracy.identifier": 0.0, "hygiene.leaks": 0.0},
        "bounds": {"controls.abstain_rate": abstain, "accuracy.identifier": 0.0, "hygiene.leaks": 0.0},
        "history": [],
    });
    std::fs::write(&path, serde_json::to_string(&base).unwrap()).expect("write baseline");
    path
}

#[test]
fn scorecard_passes_on_matching_floor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = fixture_run(dir.path(), 1.0);
    let base = fixture_baseline(dir.path(), 1.0);
    let out = scorecard(&[
        "--run",
        &run.to_string_lossy(),
        "--baseline",
        &base.to_string_lossy(),
        "--hygiene-root",
        dir.path().to_str().unwrap(),
    ]);
    assert!(out.status.success(), "floor must pass: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("pass"), "human output names passes:\n{text}");
}

#[test]
fn scorecard_flags_tampered_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = fixture_run(dir.path(), 0.5);
    let base = fixture_baseline(dir.path(), 1.0);
    let out = scorecard(&[
        "--run",
        &run.to_string_lossy(),
        "--baseline",
        &base.to_string_lossy(),
        "--hygiene-root",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "control drop must exit 2: {out:?}"
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("VIOLATION"), "human output names it:\n{text}");
}

#[test]
fn update_baseline_requires_a_reason() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = fixture_run(dir.path(), 1.0);
    let base = fixture_baseline(dir.path(), 1.0);
    let before = std::fs::read_to_string(&base).expect("read");
    let out = scorecard(&[
        "--run",
        &run.to_string_lossy(),
        "--baseline",
        &base.to_string_lossy(),
        "--update-baseline",
    ]);
    assert!(
        !out.status.success(),
        "reasonless update must fail: {out:?}"
    );
    assert_eq!(std::fs::read_to_string(&base).expect("read"), before);
}

#[test]
fn update_baseline_records_reason_and_stays_green() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = fixture_run(dir.path(), 1.0);
    let base = fixture_baseline(dir.path(), 1.0);
    // The update also refreshes bounds: the live latency probe
    // jitters run to run, and the bounds step is the designed
    // home for that noise (2x band + 1ms tolerance). Updating the
    // exact metric ratchet alone would leave the re-probe to a
    // coin flip against a zero tolerance.
    let out = scorecard(&[
        "--run",
        &run.to_string_lossy(),
        "--baseline",
        &base.to_string_lossy(),
        "--update-baseline",
        "--update-bounds",
        "--reason",
        "test promotion",
    ]);
    assert!(out.status.success(), "reasoned update applies: {out:?}");
    let second = scorecard(&[
        "--run",
        &run.to_string_lossy(),
        "--baseline",
        &base.to_string_lossy(),
        "--hygiene-root",
        dir.path().to_str().unwrap(),
    ]);
    assert!(
        second.status.success(),
        "post-update tree must be green: {second:?}"
    );
}

#[test]
fn hygiene_flags_planted_leak() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
    std::fs::write(
        dir.path().join("src/leak.rs"),
        "// where is the thing defined\npub fn x() {}\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("goldens.jsonl"),
        "{\"id\":\"q1\",\"query\":\"where is the thing defined\",\"class\":\"concept\",\"relevant\":[{\"path\":\"elsewhere.rs\"}]}",
    )
    .expect("write");
    let run = fixture_run(dir.path(), 1.0);
    let base = fixture_baseline(dir.path(), 1.0);
    let out = scorecard(&[
        "--run",
        &run.to_string_lossy(),
        "--baseline",
        &base.to_string_lossy(),
        "--goldens",
        &dir.path().join("goldens.jsonl").to_string_lossy(),
        "--hygiene-root",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "planted leak must exit 2: {out:?}"
    );
}

#[test]
fn update_refuses_a_baseline_that_stops_replaying() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = fixture_run(dir.path(), 1.0);
    let base = fixture_baseline(dir.path(), 1.0);
    let out = scorecard(&[
        "--run",
        &run.to_string_lossy(),
        "--baseline",
        &base.to_string_lossy(),
        "--update-baseline",
        "--reason",
        "adopt legacy fixture",
    ]);
    assert!(
        out.status.success(),
        "first reasoned update adopts: {out:?}"
    );
    let mut tampered: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&base).expect("read")).expect("parse");
    tampered["metrics"]["controls.abstain_rate"] = serde_json::json!(0.5);
    std::fs::write(&base, serde_json::to_string(&tampered).unwrap()).expect("tamper");
    let before = std::fs::read_to_string(&base).expect("read");
    let out = scorecard(&[
        "--run",
        &run.to_string_lossy(),
        "--baseline",
        &base.to_string_lossy(),
        "--update-baseline",
        "--reason",
        "should not land",
    ]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "diverged log must refuse: {out:?}"
    );
    assert_eq!(std::fs::read_to_string(&base).expect("read"), before);
}
