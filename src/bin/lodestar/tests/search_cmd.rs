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

fn search_ablated(
    dir: &std::path::Path,
    query: &str,
    db: &std::path::Path,
    ablate: &str,
) -> std::process::Output {
    let home = dir.to_path_buf();
    let _ = home;
    Command::new(lodestar_bin())
        .args([
            "search",
            query,
            "-w",
            &dir.to_string_lossy(),
            "-o",
            &db.to_string_lossy(),
            "-l",
            "10",
            "--compact",
            "--ablate",
            ablate,
        ])
        .current_dir(dir)
        .output()
        .expect("spawn lodestar search")
}

fn index_fixture(dir: &std::path::Path, files: &[(&str, &str)]) -> std::path::PathBuf {
    for (rel, body) in files {
        std::fs::write(dir.join(rel), body).expect("write fixture");
    }
    let home = dir.join("state");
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
    home.join("index.db")
}

fn stage_sources(text: &str) -> Vec<String> {
    serde_json::from_str::<serde_json::Value>(text)
        .expect("stdout must be one JSON envelope")
        .get("stages")
        .expect("envelope must carry stages")
        .as_array()
        .expect("stages is a list")
        .iter()
        .map(|stage| stage["source"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn ablate_flag_hidden_from_help() {
    let out = Command::new(lodestar_bin())
        .args(["search", "--help"])
        .output()
        .expect("spawn lodestar search --help");
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(
        !text.contains("--ablate"),
        "ablation stays out of help:\n{text}"
    );
    assert!(
        text.contains("--compact"),
        "help still documents real flags"
    );
}

#[test]
fn ablate_stdout_schema_identical_across_configs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = index_fixture(
        dir.path(),
        &[("app.rs", "fn alpha() {}\nfn run() {\n    alpha();\n}\n")],
    );
    for ablate in [
        "full",
        "precise",
        "phrase",
        "no-gate",
        "no-lemma",
        "no-fusion",
    ] {
        let out = search_ablated(dir.path(), "alpha", &db, ablate);
        assert!(out.status.success(), "{ablate} must exit 0: {out:?}");
        let sources = stage_sources(&stdout(&out));
        assert!(
            sources.iter().all(|source| !source.is_empty()),
            "{ablate} stages carry strings"
        );
    }
}

#[test]
fn ablate_precise_proves_restriction() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = index_fixture(
        dir.path(),
        &[("app.rs", "fn keeper() {}\nfn wicket() {}\n")],
    );
    // "keeper wicket" abstains precise (no such symbol) but the
    // unablated ladder fires phrase; precise-only must stay empty.
    let full = stage_sources(&stdout(&search_ablated(
        dir.path(),
        "keeper wicket",
        &db,
        "full",
    )));
    assert!(!full.is_empty(), "ladder fires phrase");
    let precise = stage_sources(&stdout(&search_ablated(
        dir.path(),
        "keeper wicket",
        &db,
        "precise",
    )));
    assert!(precise.is_empty(), "precise-only runs no other rung");
}

#[test]
fn ablate_no_gate_is_a_superset_of_gated() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = index_fixture(dir.path(), &[("app.rs", "fn alpha() {}\n")]);
    // Six query terms floor at three; the lone fragment mentions
    // one, so the strict gate empties what no-gate keeps.
    let query = "alpha beta gamma delta epsilon zeta";
    let gated = stage_sources(&stdout(&search_ablated(dir.path(), query, &db, "full")));
    assert!(gated.is_empty(), "strict gate drops the thin match");
    let kept = stage_sources(&stdout(&search_ablated(dir.path(), query, &db, "no-gate")));
    assert_eq!(kept, vec!["app.rs".to_string()]);
}

#[test]
fn ablate_no_fusion_supersets_precise() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = index_fixture(
        dir.path(),
        &[("app.rs", "fn alpha() {}\nfn run() {\n    alpha();\n}\n")],
    );
    let precise: std::collections::BTreeSet<String> = stage_sources(&stdout(&search_ablated(
        dir.path(),
        "alpha",
        &db,
        "precise",
    )))
    .into_iter()
    .collect();
    assert!(!precise.is_empty());
    let fused: std::collections::BTreeSet<String> = stage_sources(&stdout(&search_ablated(
        dir.path(),
        "alpha",
        &db,
        "no-fusion",
    )))
    .into_iter()
    .collect();
    assert!(
        precise.is_subset(&fused),
        "fuse-all keeps every precise hit"
    );
}

#[test]
fn ablate_lemma_off_drops_inflected_only_matches() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = index_fixture(dir.path(), &[("app.rs", "fn file() {}\nfn keeper() {}\n")]);
    let full = stage_sources(&stdout(&search_ablated(dir.path(), "files", &db, "full")));
    assert!(!full.is_empty(), "ladder bridges files→file");
    let bare = stage_sources(&stdout(&search_ablated(
        dir.path(),
        "files",
        &db,
        "no-lemma",
    )));
    assert!(bare.is_empty(), "surface-only must not bridge");
}

#[test]
fn ablate_runs_are_deterministic() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = index_fixture(
        dir.path(),
        &[("app.rs", "fn alpha() {}\nfn run() {\n    alpha();\n}\n")],
    );
    for ablate in [
        "full",
        "precise",
        "phrase",
        "no-gate",
        "no-lemma",
        "no-fusion",
    ] {
        let first = stdout(&search_ablated(dir.path(), "alpha run", &db, ablate));
        let second = stdout(&search_ablated(dir.path(), "alpha run", &db, ablate));
        assert_eq!(first, second, "{ablate} must render byte-identically");
    }
}

fn indexed(dir: &std::path::Path, files: &[(&str, &str)]) -> std::path::PathBuf {
    for (rel, body) in files {
        std::fs::write(dir.join(rel), body).expect("write fixture");
    }
    let home = dir.join("state");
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
    home.join("index.db")
}

fn served_paths(dir: &std::path::Path, db: &std::path::Path, query: &str) -> Vec<String> {
    let out = search(&[
        "search",
        query,
        "-w",
        &dir.to_string_lossy(),
        "-o",
        &db.to_string_lossy(),
        "-l",
        "10",
        "--compact",
    ]);
    assert!(out.status.success(), "search must exit 0: {out:?}");
    stages_of(&stdout(&out))
        .as_array()
        .expect("stages is a list")
        .iter()
        .map(|stage| stage["source"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn search_serves_documented_behavior_from_its_doc() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = indexed(
        dir.path(),
        &[
            (
                "app.rs",
                "/// Loads the thing from disk.\nfn alpha() -> u64 {\n    1\n}\n",
            ),
            ("other.rs", "fn bare() -> u64 {\n    2\n}\n"),
        ],
    );
    let paths = served_paths(dir.path(), &db, "loads the thing from disk");
    assert!(
        paths.iter().any(|path| path == "app.rs"),
        "doc prose must retrieve its symbol: {paths:?}"
    );
}

#[test]
fn search_serves_caller_files_for_callee_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = indexed(
        dir.path(),
        &[
            ("a.rs", "fn alpha() -> u64 {\n    1\n}\n"),
            ("b.rs", "fn beta() -> u64 {\n    alpha()\n}\n"),
        ],
    );
    // Exact: the callee's own file serves its definition.
    let direct = served_paths(dir.path(), &db, "alpha");
    assert!(direct.iter().any(|path| path == "a.rs"));
    // Relational: the caller file is reachable by resolved callee
    // name even though "beta" never names it in prose.
    let callers = served_paths(dir.path(), &db, "beta alpha");
    assert!(
        callers.iter().any(|path| path == "b.rs"),
        "caller file must be reachable: {callers:?}"
    );
}

#[test]
fn search_serves_markdown_sections_by_heading() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = indexed(
        dir.path(),
        &[(
            "guide.md",
            "# Module table\n\nThis crate exposes three components.\n\n## Builders\n\nUse builders to construct configs.\n",
        )],
    );
    let paths = served_paths(dir.path(), &db, "module table components");
    assert!(
        paths.iter().any(|path| path == "guide.md"),
        "doc prose must retrieve its section: {paths:?}"
    );
}

#[test]
fn search_serves_documented_behavior_by_its_prose() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("app.rs"),
        "/// Loads the thing from disk.\nfn alpha() -> u64 {\n    1\n}\nfn bare() -> u64 {\n    2\n}\n",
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
        "loads the thing",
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
    let paths: Vec<&str> = stages
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["source"].as_str().unwrap())
        .collect();
    assert!(
        paths.contains(&"app.rs"),
        "doc prose must resolve to its symbol file: {paths:?}"
    );
}

#[test]
fn search_serves_caller_files_by_callee_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn alpha() -> u64 {\n    1\n}\n").expect("write");
    std::fs::write(
        dir.path().join("b.rs"),
        "fn beta() -> u64 {\n    alpha()\n}\n",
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
        "beta alpha",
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
    let paths: Vec<&str> = stages
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["source"].as_str().unwrap())
        .collect();
    assert!(
        paths.contains(&"b.rs"),
        "caller file must be reachable by callee name: {paths:?}"
    );
}
