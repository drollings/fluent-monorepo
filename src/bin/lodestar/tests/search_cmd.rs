//! `search` / `search-batch` contract tests: the exact CLI shape the
//! bench harness drives (`search <query> -w <ws> -o <db> -l <n>
//! --compact`, batch rows `{"id","query"}` in, one `{"id","output"}`
//! JSONL line per id out). Included via `[[test]]`, per repo
//! convention. Hermetic: temp workspaces, built binary, no model;
//! missing index serves the pinned empty envelope.

#[path = "common.rs"]
mod common;

use common::{lodestar_bin, run, stdout};
use std::process::Command;

fn search(args: &[&str]) -> std::process::Output {
    Command::new(lodestar_bin())
        .args(args)
        .current_dir(std::env::temp_dir())
        .output()
        .expect("spawn lodestar search")
}

fn stages_of(text: &str) -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(text)
        .expect("stdout must be one JSON envelope")
        .get("stages")
        .expect("envelope must carry stages")
        .clone()
}

#[test]
fn search_returns_empty_envelope_with_zero_exit() {
    let out = search(&[
        "search",
        "where is anything",
        "-w",
        ".",
        "-o",
        "x.db",
        "-l",
        "10",
        "--compact",
    ]);
    assert!(out.status.success(), "search must exit 0: {out:?}");
    assert!(stages_of(&stdout(&out)).as_array().unwrap().is_empty());
}

#[test]
fn search_serves_ranked_paths_from_a_real_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("app.rs"),
        "fn alpha() {}\nfn run() {\n    alpha();\n}\n",
    )
    .expect("write");
    let home = dir.path().join("state");
    let out = run(
        dir.path(),
        &["init", "--state-dir", &home.to_string_lossy()],
    );
    assert!(out.status.success());
    let out = run(
        dir.path(),
        &[
            "index",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
    );
    assert!(out.status.success(), "index must exit 0: {out:?}");
    let db = home.join("index.db");
    let out = search(&[
        "search",
        "alpha",
        "-w",
        &dir.path().to_string_lossy(),
        "-o",
        &db.to_string_lossy(),
        "-l",
        "10",
        "--compact",
    ]);
    assert!(out.status.success(), "search must exit 0: {out:?}");
    let stages = stages_of(&stdout(&out));
    let sources: Vec<&str> = stages
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["source"].as_str().unwrap())
        .collect();
    assert_eq!(
        sources,
        vec!["app.rs"],
        "exact symbol resolves: {sources:?}"
    );
}

#[test]
fn search_batch_round_trips_ids_in_input_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("in.jsonl");
    std::fs::write(
        &input,
        "{\"id\":\"b\",\"query\":\"second\"}\n\n{\"id\":\"a\",\"query\":\"first\"}\n",
    )
    .expect("write input");
    let out = run(
        dir.path(),
        &[
            "search-batch",
            "--input",
            &input.to_string_lossy(),
            "-w",
            ".",
            "-o",
            "x.db",
            "-l",
            "10",
            "--compact",
        ],
    );
    assert!(out.status.success(), "batch must exit 0: {out:?}");
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "one line per id, blanks skipped");
    let first: serde_json::Value = serde_json::from_str(lines[0]).expect("line parses");
    let second: serde_json::Value = serde_json::from_str(lines[1]).expect("line parses");
    assert_eq!(first["id"], "b");
    assert_eq!(second["id"], "a");
    for row in [&first, &second] {
        let rendered = row["output"].as_str().expect("output is a string");
        assert!(stages_of(rendered).as_array().unwrap().is_empty());
    }
}

#[test]
fn search_batch_rejects_malformed_rows_loudly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("bad.jsonl");
    std::fs::write(&input, "{\"id\":\"ok\",\"query\":\"q\"}\nnot json\n").expect("write");
    let out = run(
        dir.path(),
        &["search-batch", "--input", &input.to_string_lossy()],
    );
    assert!(!out.status.success(), "malformed rows must fail loudly");
}

#[test]
fn batch_output_matches_serial_output_byte_for_byte() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("one.jsonl");
    std::fs::write(&input, "{\"id\":\"q1\",\"query\":\"hello\"}\n").expect("write");
    let batch = run(
        dir.path(),
        &[
            "search-batch",
            "--input",
            &input.to_string_lossy(),
            "-w",
            ".",
            "-o",
            "x.db",
            "-l",
            "10",
            "--compact",
        ],
    );
    assert!(batch.status.success());
    let row: serde_json::Value = serde_json::from_str(stdout(&batch).trim()).expect("one line");
    let serial = search(&[
        "search",
        "hello",
        "-w",
        ".",
        "-o",
        "x.db",
        "-l",
        "10",
        "--compact",
    ]);
    assert!(serial.status.success());
    assert_eq!(
        row["output"].as_str().unwrap(),
        stdout(&serial),
        "batch must echo the serial rendering verbatim"
    );
}
