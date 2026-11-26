//! Concurrency + profile contracts: `--profile` keeps stdout
//! byte-identical while timings land on stderr, 8-way concurrent
//! explains match serial output, and reads during a write stay
//! valid JSON with a converging tail. Hermetic: tempdirs, spawned
//! binary, no network; no duration asserts anywhere.

#[path = "common.rs"]
mod common;

use common::{run, stdout};
use std::path::Path;

fn fixture(dir: &Path) {
    std::fs::write(
        dir.join("app.rs"),
        "use store::Item;\nfn run() {\n    boot();\n    Item::load();\n    helper();\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.join("store.rs"),
        "pub struct Item;\nimpl Item {\n    fn load(&self) {}\n}\nfn boot() {}\nfn helper() {}\n",
    )
    .expect("write");
    std::fs::write(dir.join("other.rs"), "fn helper() {}\nfn lone() {}\n").expect("write");
}

fn state(dir: &Path) -> std::path::PathBuf {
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

fn explain(dir: &Path, extra: &[&str]) -> std::process::Output {
    let home = state(dir);
    let mut owned = vec![
        "explain".to_string(),
        "--query".to_string(),
        "Item".to_string(),
        "--root".to_string(),
        dir.to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        home.to_string_lossy().into_owned(),
    ];
    owned.extend(extra.iter().map(std::string::ToString::to_string));
    let borrowed: Vec<&str> = owned.iter().map(String::as_str).collect();
    run(dir, &borrowed)
}

#[test]
fn profile_flag_keeps_stdout_identical_with_timings_on_stderr() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    init_and_index(dir.path());
    let plain = explain(dir.path(), &[]);
    let profiled = explain(dir.path(), &["--profile"]);
    assert!(plain.status.success() && profiled.status.success());
    assert_eq!(stdout(&plain), stdout(&profiled));
    let stderr = String::from_utf8_lossy(&profiled.stderr).into_owned();
    let phases: Vec<serde_json::Value> =
        serde_json::from_str(stderr.trim()).expect("stderr timings");
    let names: Vec<&str> = phases
        .iter()
        .map(|phase| {
            phase
                .get("phase")
                .and_then(|name| name.as_str())
                .unwrap_or("")
        })
        .collect();
    assert_eq!(
        names,
        vec![
            "open_index",
            "intent",
            "recall",
            "gate",
            "verbs",
            "dependents",
            "compose"
        ]
    );
}

#[test]
fn eight_way_concurrent_explains_match_serial() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    init_and_index(dir.path());
    let serial = stdout(&explain(dir.path(), &[]));
    let root = dir.path().to_path_buf();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let root = root.clone();
        handles.push(std::thread::spawn(move || stdout(&explain(&root, &[]))));
    }
    for handle in handles {
        assert_eq!(handle.join().expect("worker"), serial);
    }
}

#[test]
fn reads_during_write_stay_valid_and_converge() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    init_and_index(dir.path());
    let home = state(dir.path());
    let root = dir.path().to_path_buf();
    let index_home = home.clone();
    let index_root = root.clone();
    let writer = std::thread::spawn(move || {
        run(
            &index_root,
            &[
                "index",
                "--root",
                &index_root.to_string_lossy(),
                "--state-dir",
                &index_home.to_string_lossy(),
            ],
        )
    });
    let mut handles = Vec::new();
    for _ in 0..4 {
        let root = root.clone();
        handles.push(std::thread::spawn(move || explain(&root, &[])));
    }
    let mut outputs = Vec::new();
    for handle in handles {
        let out = handle.join().expect("reader");
        assert!(out.status.success(), "reader survives the write: {out:?}");
        serde_json::from_str::<serde_json::Value>(&stdout(&out)).expect("valid envelope");
        outputs.push(stdout(&out));
    }
    let write_out = writer.join().expect("writer");
    assert!(
        write_out.status.success(),
        "writer converges: {write_out:?}"
    );
    let tail = stdout(&explain(&root, &[]));
    serde_json::from_str::<serde_json::Value>(&tail).expect("valid tail");
}
