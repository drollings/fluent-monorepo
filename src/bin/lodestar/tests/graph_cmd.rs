//! Graph-verb contracts: T1 goldens for `modules` and `call-web`
//! (schemas, sorting, empty-on-unknown, depth refusal), T8
//! dual-format byte checks (JSON vs JSONL parse-equal). Hermetic:
//! tempdirs, spawned binary, no network.

#[path = "common.rs"]
mod common;

use common::{run, stdout};
use std::path::{Path, PathBuf};

fn fixture(dir: &Path) {
    std::fs::write(
        dir.join("app.rs"),
        "use store::Item;\nfn run() {\n    boot();\n    Item::load();\n    helper();\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.join("store.rs"),
        "pub struct Item;\nimpl Item {\n    fn load(&self) {}\n}\nfn helper() {}\n",
    )
    .expect("write");
    std::fs::write(dir.join("other.rs"), "fn helper() {}\nfn lone() {}\n").expect("write");
    std::fs::write(
        dir.join("dangle.rs"),
        "use nowhere::Thing;\nfn stray() {}\n",
    )
    .expect("write");
}

fn state(dir: &Path) -> PathBuf {
    dir.join("state")
}

fn init_and_index(dir: &Path) {
    let home = state(dir);
    let out = run(dir, &["init", "--state-dir", &home.to_string_lossy()]);
    assert!(out.status.success(), "init must exit 0: {out:?}");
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
}

fn graph(dir: &Path, args: &[&str]) -> serde_json::Value {
    let out = run(dir, args);
    assert!(out.status.success(), "graph verb must exit 0: {out:?}");
    serde_json::from_str(&stdout(&out)).expect("json")
}

#[test]
fn modules_lists_files_with_visible_dangling_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    init_and_index(dir.path());
    let home = state(dir.path());
    let value = graph(
        dir.path(),
        &[
            "modules",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
    );
    assert_eq!(value["schema"], "lodestar.module-graph/1");
    let paths: Vec<&str> = value["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|node| node["path"].as_str().expect("path"))
        .collect();
    assert_eq!(paths, vec!["app.rs", "dangle.rs", "other.rs", "store.rs"]);
    let dangling = value["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .find(|edge| edge["from"] == "dangle.rs")
        .expect("dangling edge");
    assert!(dangling["to"].is_null());
}

#[test]
fn call_web_centers_on_focus_with_verified_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    init_and_index(dir.path());
    let home = state(dir.path());
    let value = graph(
        dir.path(),
        &[
            "call-web",
            "--symbol",
            "helper",
            "--depth",
            "1",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
    );
    assert_eq!(value["schema"], "lodestar.call-web/1");
    assert_eq!(value["focus"], "helper");
    assert_eq!(value["depth"], 1);
    let names: Vec<&str> = value["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|node| node["name"].as_str().expect("name"))
        .collect();
    assert!(names.contains(&"run"), "caller joins: {names:?}");
    assert_eq!(
        names.iter().filter(|name| *name == &"helper").count(),
        2,
        "collisions listed"
    );
}

#[test]
fn dual_format_parses_equal() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    init_and_index(dir.path());
    let home = state(dir.path());
    let root = dir.path().to_string_lossy().to_string();
    let home = home.to_string_lossy().to_string();
    let json = graph(
        dir.path(),
        &["modules", "--root", &root, "--state-dir", &home],
    );
    let out = run(
        dir.path(),
        &[
            "modules",
            "--root",
            &root,
            "--state-dir",
            &home,
            "--format",
            "jsonl",
        ],
    );
    assert!(out.status.success(), "jsonl must exit 0: {out:?}");
    let line = stdout(&out);
    assert_eq!(line.lines().count(), 1, "one object per line");
    let jsonl: serde_json::Value = serde_json::from_str(&line).expect("jsonl");
    assert_eq!(json, jsonl, "dual format byte-checks after parse");
}

#[test]
fn unknown_focus_serves_empty_and_depth_refuses() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    init_and_index(dir.path());
    let home = state(dir.path()).to_string_lossy().to_string();
    let root = dir.path().to_string_lossy().to_string();
    let value = graph(
        dir.path(),
        &[
            "call-web",
            "--symbol",
            "missing_symbol",
            "--root",
            &root,
            "--state-dir",
            &home,
        ],
    );
    assert!(value["nodes"].as_array().expect("nodes").is_empty());
    assert!(value["edges"].as_array().expect("edges").is_empty());
    let out = run(
        dir.path(),
        &[
            "call-web",
            "--symbol",
            "helper",
            "--depth",
            "99",
            "--root",
            &root,
            "--state-dir",
            &home,
        ],
    );
    assert!(!out.status.success(), "past-cap depth refuses");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("depth"), "refusal names depth: {stderr}");
}
