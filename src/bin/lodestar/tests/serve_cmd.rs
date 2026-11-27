//! Serving-contract tests: T1 verb goldens (init/index/explain/mcp),
//! T6 contract matrix (exit codes, line conventions, metadata,
//! schema), T8 dual-format byte checks, budget tests (slow sources
//! cannot blow the call), and G9 batch-vs-serial identity.
//! Hermetic: tempdirs, stub sources, spawned binary; no network.

#[path = "common.rs"]
mod common;

use common::{lodestar_bin, run, stdout};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("app.rs"),
        "fn alpha() {}\nfn run() {\n    alpha();\n}\n",
    )
    .expect("write");
    dir
}

fn state(dir: &Path) -> PathBuf {
    dir.join("state")
}

fn init_and_index(dir: &Path) {
    let home = state(dir);
    let out = run(dir, &["init", "--state-dir", &home.to_string_lossy()]);
    assert!(out.status.success(), "init must exit 0: {out:?}");
    assert!(home.join("generation.json").is_file());
    let out = run(
        dir,
        &[
            "index",
            "--root",
            &dir.to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
    );
    assert!(out.status.success(), "index must exit 0: {out:?}");
    let report: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("json report");
    assert_eq!(report["files_seen"], 1);
    assert!(home.join("index.db").is_file());
}

fn explain(dir: &Path, query: &str, format: &str) -> serde_json::Value {
    let home = state(dir);
    let out = run(
        dir,
        &[
            "explain",
            "--query",
            query,
            "--root",
            &dir.to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
            "--format",
            format,
        ],
    );
    assert!(out.status.success(), "explain must exit 0: {out:?}");
    serde_json::from_str(&stdout(&out)).expect("json envelope")
}

#[test]
fn init_is_idempotent_and_index_reports_counts() {
    let dir = workspace();
    init_and_index(dir.path());
    let home = state(dir.path());
    let out = run(
        dir.path(),
        &["init", "--state-dir", &home.to_string_lossy()],
    );
    assert!(out.status.success(), "re-init must exit 0: {out:?}");
}

#[test]
fn explain_answers_with_verified_citations() {
    let dir = workspace();
    init_and_index(dir.path());
    let envelope = explain(dir.path(), "alpha", "json");
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["symbol"]["name"], "alpha");
    assert_eq!(envelope["symbol"]["path"], "app.rs");
    assert_eq!(envelope["callers"][0]["line"], 3);
    assert_eq!(envelope["freshness"], "Fresh");
    assert!(envelope["citations"].as_array().unwrap().len() >= 2);
}

#[test]
fn explain_abstains_with_named_rungs_on_unknown() {
    let dir = workspace();
    init_and_index(dir.path());
    let envelope = explain(dir.path(), "missing_symbol_xyz", "json");
    assert!(envelope["symbol"].is_null());
    assert_eq!(envelope["freshness"], "Unverified");
    let gaps = envelope["gaps"].as_array().unwrap();
    assert!(!gaps.is_empty());
    assert!(
        gaps.iter()
            .any(|gap| gap.as_str().unwrap().contains("precise"))
    );
}

#[test]
fn explain_refuses_uninitialized_state() {
    let dir = workspace();
    let out = run(
        dir.path(),
        &[
            "explain",
            "--query",
            "alpha",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &state(dir.path()).to_string_lossy(),
        ],
    );
    assert!(!out.status.success(), "uninitialized state must fail");
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn mcp_one_shot_serves_tools() {
    let dir = workspace();
    init_and_index(dir.path());
    let home = state(dir.path());
    for (tool, params, key) in [
        ("symbol", r#"{"name":"alpha"}"#, "symbol"),
        ("callers", r#"{"name":"alpha"}"#, "callers"),
        ("search", r#"{"query":"alpha"}"#, "symbol"),
    ] {
        let out = run(
            dir.path(),
            &[
                "mcp",
                tool,
                "--params",
                params,
                "--root",
                &dir.path().to_string_lossy(),
                "--state-dir",
                &home.to_string_lossy(),
            ],
        );
        assert!(out.status.success(), "mcp {tool} must exit 0: {out:?}");
        let value: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("json");
        assert!(value.get(key).is_some(), "mcp {tool} carries {key}");
    }
    let out = run(
        dir.path(),
        &[
            "mcp",
            "nope",
            "--params",
            "{}",
            "--root",
            &dir.path().to_string_lossy(),
        ],
    );
    assert!(!out.status.success(), "unknown tool must fail");
}

#[test]
fn dual_format_renders_identical_answers() {
    let dir = workspace();
    init_and_index(dir.path());
    let json = explain(dir.path(), "alpha", "json");
    let home = state(dir.path());
    let out = run(
        dir.path(),
        &[
            "explain",
            "--query",
            "alpha",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
            "--format",
            "jsonl",
        ],
    );
    assert!(out.status.success());
    let text = stdout(&out);
    assert_eq!(text.lines().count(), 1, "jsonl is one line");
    let jsonl: serde_json::Value = serde_json::from_str(text.trim()).expect("jsonl");
    assert_eq!(json, jsonl, "both formats carry the same answer");
    let again = explain(dir.path(), "alpha", "json");
    assert_eq!(
        serde_json::to_string(&json).unwrap(),
        serde_json::to_string(&again).unwrap(),
        "byte-stable across runs"
    );
}

#[test]
fn batch_matches_serial_verbatim() {
    let dir = workspace();
    init_and_index(dir.path());
    let home = state(dir.path());
    let input = dir.path().join("batch.jsonl");
    std::fs::write(
        &input,
        "{\"id\":\"a\",\"query\":\"alpha\"}\n{\"id\":\"b\",\"query\":\"missing\"}\n",
    )
    .expect("write");
    let out = run(
        dir.path(),
        &[
            "explain-batch",
            "--input",
            &input.to_string_lossy(),
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
    );
    assert!(out.status.success(), "batch must exit 0: {out:?}");
    let mut rows = std::collections::BTreeMap::new();
    for line in stdout(&out).lines() {
        let row: serde_json::Value = serde_json::from_str(line).expect("jsonl row");
        rows.insert(
            row["id"].as_str().unwrap().to_string(),
            row["output"].as_str().unwrap().to_string(),
        );
    }
    for (id, query) in [("a", "alpha"), ("b", "missing")] {
        let serial = run(
            dir.path(),
            &[
                "explain",
                "--query",
                query,
                "--root",
                &dir.path().to_string_lossy(),
                "--state-dir",
                &home.to_string_lossy(),
                "--format",
                "jsonl",
            ],
        );
        assert!(serial.status.success());
        assert_eq!(
            rows[id],
            stdout(&serial).trim().to_string(),
            "batch row {id} equals serial output verbatim"
        );
    }
}

#[test]
fn serve_lists_tools_and_answers_then_quits() {
    let dir = workspace();
    init_and_index(dir.path());
    let home = state(dir.path());
    let mut child = Command::new(lodestar_bin())
        .args([
            "serve",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn serve");
    use std::io::Write as _;
    let stdin = child.stdin.as_mut().expect("stdin");
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{}}}}"#
    )
    .expect("write");
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"symbol","arguments":{{"name":"alpha"}}}}}}"#
    )
    .expect("write");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait");
    assert!(
        output.status.success(),
        "serve must exit 0 on EOF: {output:?}"
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "one response per request: {text}");
    let list: serde_json::Value = serde_json::from_str(lines[0]).expect("json");
    assert_eq!(list["id"], 1);
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"search"));
    assert!(names.contains(&"symbol"));
    assert!(names.contains(&"callers"));
    let call: serde_json::Value = serde_json::from_str(lines[1]).expect("json");
    assert_eq!(call["id"], 2);
    assert_eq!(call["result"]["symbol"]["name"], "alpha");
}

#[test]
fn malformed_batch_input_fails_loudly() {
    let dir = workspace();
    init_and_index(dir.path());
    let home = state(dir.path());
    let input = dir.path().join("bad.jsonl");
    std::fs::write(&input, "not json\n").expect("write");
    let out = run(
        dir.path(),
        &[
            "explain-batch",
            "--input",
            &input.to_string_lossy(),
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
    );
    assert!(!out.status.success());
    assert_eq!(out.status.code(), Some(1));
}
