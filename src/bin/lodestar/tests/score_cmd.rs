//! Score verb contract: usage errors without a network, help text
//! documents the flags, missing index refuses with a repair hint.
//! Hermetic: tempdirs, no endpoint, no inference — every case
//! fails before any transport could run.

use std::path::{Path, PathBuf};

fn lodestar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lodestar"))
}

fn spawn(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    // Scrub endpoint configuration: hermetic runs must never see
    // a real endpoint, configured or not.
    let mut command = std::process::Command::new(lodestar_bin());
    command.args(args).current_dir(dir);
    command.env_remove("LODESTAR_OPENAI_BASE_URL");
    command.env_remove("LODESTAR_OPENAI_MODEL");
    command.env_remove("LODESTAR_OPENAI_API_KEY");
    // Hermetic means hermetic: never let a ambient proxy turn a
    // closed loopback port into a dialed one.
    for var in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        command.env_remove(var);
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("spawn lodestar")
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn score_requires_state_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = spawn(dir.path(), &["score"], &[]);
    assert!(!out.status.success(), "missing state dir must fail");
    assert!(
        stderr(&out).contains("state dir"),
        "usage error names the state dir: {}",
        stderr(&out)
    );
}

#[test]
fn score_needs_index_first() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("state");
    std::fs::create_dir_all(&home).expect("mkdirs");
    let out = spawn(
        dir.path(),
        &[
            "score",
            "--state-dir",
            &home.to_string_lossy(),
            "--model",
            "test",
            "--base-url",
            "http://127.0.0.1:9/",
        ],
        &[],
    );
    assert!(!out.status.success(), "missing index must fail");
    assert!(
        stderr(&out).contains("index"),
        "error points at indexing first: {}",
        stderr(&out)
    );
}

#[test]
fn score_help_documents_flags() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = spawn(dir.path(), &["score", "--help"], &[]);
    assert!(out.status.success(), "score --help must exit 0: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    for needle in ["--state-dir", "--model", "--base-url"] {
        assert!(text.contains(needle), "help documents {needle}:\n{text}");
    }
}

/// Hermetic end-to-end: sync a fixture, score against a stub
/// endpoint on loopback, assert rows land; a second run reuses
/// them instead of re-billing. No real network, no model.
#[test]
fn score_persists_verdicts_and_converges_on_rerun() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("a.rs"),
        "/// Loads the file.\nfn load() {}\n/// Calls `gone`.\nfn run() {}\nfn bare() {}\n",
    )
    .expect("write");
    let home = dir.path().join("state");
    let out = spawn(
        dir.path(),
        &[
            "index",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
        &[],
    );
    assert!(out.status.success(), "index must exit 0: {out:?}");

    let canned = "{\"choices\":[{\"message\":{\"content\":\"{\\\"verdict\\\":\\\"ok\\\",\\\"spans\\\":[],\\\"confidence\\\":0.9,\\\"note\\\":\\\"stub\\\"}\"}}]}".to_string();
    let serve = |expected: usize| {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("port").port();
        let body = canned.clone();
        let handle = std::thread::spawn(move || {
            listener
                .set_nonblocking(true)
                .expect("nonblocking accept");
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_secs(15);
            let mut served = 0;
            while served < expected {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = vec![0u8; 65536];
                        let Ok(n) = stream.read(&mut buf) else {
                            break;
                        };
                        let text = String::from_utf8_lossy(&buf[..n]).to_string();
                        debug_assert!(
                            text.contains("chat/completions"),
                            "verb posts to the completions path"
                        );
                        let reply = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(reply.as_bytes());
                        served += 1;
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        if std::time::Instant::now() > deadline {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            served
        });
        (port, handle)
    };

    // First run scores the two documented, non-todo symbols.
    let (port, stub) = serve(2);
    let out = spawn(
        dir.path(),
        &[
            "score",
            "--state-dir",
            &home.to_string_lossy(),
            "--model",
            "test",
            "--base-url",
            &format!("http://127.0.0.1:{port}"),
        ],
        &[("LODESTAR_OPENAI_API_KEY", "test-key")],
    );
    assert_eq!(stub.join().expect("stub joins"), 2);
    assert!(out.status.success(), "score must exit 0: {out:?}");
    let summary: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("summary is JSON");
    assert_eq!(summary["scored"], 2);
    assert_eq!(summary["unjudged"], 0);
    let db = rusqlite::Connection::open(home.join("scores.db")).expect("scores.db");
    let rows: Vec<(String, String, f64)> = db
        .prepare("SELECT symbol_name, verdict, confidence FROM model_scores ORDER BY symbol_name")
        .expect("query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("rows")
        .map(|row| row.expect("row"))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("load".to_string(), "ok".to_string(), 0.9),
            ("run".to_string(), "ok".to_string(), 0.9),
        ]
    );

    // Second run converges without touching the network: point
    // at a closed port, so any call would fail loudly instead of
    // silently passing.
    let out = spawn(
        dir.path(),
        &[
            "score",
            "--state-dir",
            &home.to_string_lossy(),
            "--model",
            "test",
            "--base-url",
            "http://127.0.0.1:9/",
        ],
        &[("LODESTAR_OPENAI_API_KEY", "test-key")],
    );
    assert!(out.status.success(), "rescore must exit 0: {out:?}");
    let summary: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("summary is JSON");
    assert_eq!(summary["reused"], 2, "converged rows reuse: {summary:?}");
    assert_eq!(summary["scored"], 0);
    assert_eq!(summary["unjudged"], 0);
}
