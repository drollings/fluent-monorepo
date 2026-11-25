//! Cold-start golden harness: hermetic CLI runs on a fixed fixture tree.
//!
//! Pins section order, citation count, no duplicate file across the
//! citation list, balanced fences, and output size. The machine
//! envelope contract is pinned through `--format json` (the markdown
//! view no longer renders it). Evidence-only (`--no-llm`): no model
//! is dialed.

#[path = "common.rs"]
mod common;

use common::{run, stdout, sync, workspace as _workspace};

#[test]
fn goldens_workspace_scaffold_exists() {
    let dir = _workspace();
    assert!(dir.path().join("lib.rs").is_file());
}

/// Fixed fixture: two code files plus one doc, synced once.
fn golden_fixture() -> (tempfile::TempDir, String, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("lib.rs"),
        "/// Adds one.\npub fn alpha() -> u64 {\n    1\n}\n",
    )
    .expect("write lib");
    std::fs::write(
        root.join("beta.rs"),
        "/// Adds two.\npub fn beta() -> u64 {\n    2\n}\n",
    )
    .expect("write beta");
    std::fs::create_dir_all(root.join("doc")).expect("mkdir doc");
    std::fs::write(
        root.join("doc").join("notes.md"),
        "# Notes\n\nThe alpha helper adds one to every total.\n",
    )
    .expect("write doc");
    std::fs::create_dir_all(root.join(".guidance")).expect("mkdir guidance");
    std::fs::write(
        root.join(".guidance-context.json"),
        r#"{"src_dirs": ["."]}"#,
    )
    .expect("write config");
    let db = root.join(".golden.db").to_string_lossy().into_owned();
    let json_dir = root.join(".guidance").to_string_lossy().into_owned();
    let ws = root.to_string_lossy().into_owned();
    sync(dir.path(), ".golden.db", false);
    (dir, ws, json_dir, db)
}

fn explain(dir: &std::path::Path, ws: &str, json_dir: &str, db: &str, query: &str) -> String {
    let out = run(
        dir,
        &[
            "explain",
            query,
            "--workspace",
            ws,
            "--guidance",
            json_dir,
            "--db",
            db,
            "--no-llm",
        ],
    );
    assert!(out.status.success(), "explain failed: {out:?}");
    stdout(&out)
}

fn section_positions(text: &str) -> Vec<(&'static str, Option<usize>)> {
    [
        "### Coverage",
        "### From the project map",
        "### From the docs",
        "### From the capabilities",
        "### Top matches",
        "### Call graph",
        "### Citations",
        "### Answer",
        "### Gaps",
    ]
    .iter()
    .map(|marker| (*marker, text.find(marker)))
    .collect()
}

fn citations_of(text: &str) -> Vec<String> {
    // Rendered citation rows live under `### Citations`, one `- ` row
    // per citation, up to the next section.
    let Some(body) = text.split("### Citations").nth(1) else {
        return Vec::new();
    };
    let end = body.find("\n### ").unwrap_or(body.len());
    body[..end]
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .map(str::to_string)
        .collect()
}

fn count_fences(text: &str) -> usize {
    text.matches("```").count()
}

#[test]
fn goldens_section_order_is_stable() {
    let (temp, ws, json_dir, db) = golden_fixture();
    let text = explain(temp.path(), &ws, &json_dir, &db, "alpha helper");
    let positions = section_positions(&text);
    let required = [
        "### Coverage",
        "### From the project map",
        "### From the docs",
        "### Top matches",
        "### Citations",
    ];
    for marker in required {
        assert!(text.contains(marker), "missing {marker}:\n{text}");
    }
    let mut last = 0usize;
    for marker in required {
        let pos = text.find(marker).expect(marker);
        assert!(pos >= last, "order violated at {marker}:\n{text}");
        last = pos;
    }
    let _ = positions;
}

#[test]
fn goldens_citations_are_counted_and_deduped() {
    let (temp, ws, json_dir, db) = golden_fixture();
    let text = explain(temp.path(), &ws, &json_dir, &db, "alpha helper");
    let cites = citations_of(&text);
    assert!(!cites.is_empty(), "fixture query cites: {text}");
    let mut files = std::collections::HashSet::new();
    for rendered in &cites {
        let file = rendered.split(':').next().unwrap_or(rendered);
        assert!(
            files.insert(file.to_string()),
            "duplicate file across citations: {rendered}\n{text}"
        );
    }
}

/// Multi-term citations stay AND-first: prose partials cite,
/// partial code rows never reach the list.
#[test]
fn goldens_citations_name_code_fixtures_for_partial_matches() {
    let (temp, ws, json_dir, db) = golden_fixture();
    let text = explain(temp.path(), &ws, &json_dir, &db, "alpha helper");
    let citations_body = text.split("### Citations").nth(1).unwrap_or("");
    assert!(
        citations_body.contains("notes.md"),
        "prose partial cites: {citations_body}"
    );
    assert!(
        !citations_body.contains("lib.rs") && !citations_body.contains("beta.rs"),
        "no partial code citations: {citations_body}"
    );
}

#[test]
fn goldens_fences_balance() {
    let (temp, ws, json_dir, db) = golden_fixture();
    let text = explain(temp.path(), &ws, &json_dir, &db, "alpha helper");
    let fences = count_fences(&text);
    assert_eq!(fences % 2, 0, "unbalanced fences ({fences}):\n{text}");
}

#[test]
fn goldens_json_envelope_is_valid() {
    // The machine contract lives behind `--format json`: schema
    // version plus the keys orchestrators consume.
    let (temp, ws, json_dir, db) = golden_fixture();
    let out = run(
        temp.path(),
        &[
            "explain",
            "alpha helper",
            "--workspace",
            &ws,
            "--guidance",
            &json_dir,
            "--db",
            &db,
            "--no-llm",
            "--format",
            "json",
        ],
    );
    assert!(out.status.success(), "json explain failed: {out:?}");
    let envelope: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("envelope parses");
    assert_eq!(envelope.get("schema_version"), Some(&serde_json::json!(2)));
    for key in [
        "intent",
        "route",
        "gaps",
        "citations",
        "coverage",
        "claims",
        "tokens",
        "latency_ms",
        "degraded",
        "models",
        "answer_mode",
        "cache",
    ] {
        assert!(envelope.get(key).is_some(), "missing {key}: {envelope}");
    }
    assert!(
        envelope
            .get("citations")
            .and_then(|value| value.as_array())
            .is_some_and(|cites| !cites.is_empty()),
        "fixture query cites: {envelope}"
    );
}

#[test]
fn goldens_output_size_is_bounded() {
    let (temp, ws, json_dir, db) = golden_fixture();
    let text = explain(temp.path(), &ws, &json_dir, &db, "alpha helper");
    assert!(text.len() > 500, "answer renders substance: {}", text.len());
    assert!(
        text.len() < 120_000,
        "golden output bounded: {}",
        text.len()
    );
}

#[test]
fn goldens_control_stays_unanswered() {
    let (temp, ws, json_dir, db) = golden_fixture();
    let text = explain(
        temp.path(),
        &ws,
        &json_dir,
        &db,
        "zzqy nonexistent token zzz",
    );
    assert!(
        !text.contains("### Answer"),
        "controls answer nothing:\n{text}"
    );
    let cites = citations_of(&text);
    assert!(cites.is_empty(), "controls cite nothing: {text}");
}

#[test]
fn goldens_no_llm_runs_are_byte_identical() {
    // No model in the call path: two runs print byte-identical output.
    let (temp, ws, json_dir, db) = golden_fixture();
    let dir = temp.path();
    let run_once = || {
        let out = run(
            dir,
            &[
                "explain",
                "alpha helper",
                "--workspace",
                &ws,
                "--guidance",
                &json_dir,
                "--db",
                &db,
                "--no-llm",
            ],
        );
        assert!(out.status.success(), "{out:?}");
        stdout(&out)
    };
    let first = run_once();
    let second = run_once();
    assert_eq!(first, second);
}
