//! Hermeticity guard: no unconfigured network anywhere in the
//! project. Raw sockets, HTTP stacks, and hardcoded hosts are
//! banned in every lodestar source; the only network path is the
//! shared client inside the OpenAI runner (the configured
//! endpoint), and only that file may reference it.

use std::path::PathBuf;

/// Banned substrings: raw sockets, client stacks, hardcoded hosts.
const BANNED: &[&str] = &[
    "TcpStream",
    "UdpSocket",
    "tokio::net",
    "reqwest::",
    "hyper::",
    "SocketAddr",
    "http://",
    "https://",
    "127.0.0.1",
    "localhost",
];

fn source_dirs() -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_src = root
        .ancestors()
        .nth(1)
        .expect("crate sits one level under the workspace src dir")
        .to_path_buf();
    vec![
        root.join("src"),
        workspace_src.join("bin").join("lodestar").join("src"),
    ]
}

fn rust_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_unconfigured_network_in_lodestar_sources() {
    let mut offenders = Vec::new();
    for dir in source_dirs() {
        let mut files = Vec::new();
        rust_files(&dir, &mut files);
        assert!(
            !files.is_empty(),
            "expected sources under {}",
            dir.display()
        );
        for path in files {
            let text = std::fs::read_to_string(&path).expect("read source");
            for (index, line) in text.lines().enumerate() {
                for banned in BANNED {
                    if line.contains(banned) {
                        offenders.push(format!("{}:{}: {banned}", path.display(), index + 1));
                    }
                }
            }
        }
    }
    assert!(offenders.is_empty(), "unconfigured network: {offenders:?}");
}

#[test]
fn only_the_openai_runner_touches_the_shared_client() {
    let mut users = Vec::new();
    for dir in source_dirs() {
        let mut files = Vec::new();
        rust_files(&dir, &mut files);
        for path in files {
            let text = std::fs::read_to_string(&path).expect("read source");
            if text.contains("shared_http_client") {
                users.push(path.display().to_string());
            }
        }
    }
    assert_eq!(users.len(), 1, "exactly one network path: {users:?}");
    assert!(
        users[0].ends_with("openai.rs"),
        "unexpected owner: {users:?}"
    );
}
