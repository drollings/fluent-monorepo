//! 12-factor config + stream contracts: env supplies root, state
//! dir, and limit when flags are absent; flags beat env; a bad env
//! limit is refused with a usage error; runtime errors land on
//! stderr with stdout empty. Hermetic: tempdirs, no network.

use std::path::{Path, PathBuf};

fn lodestar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lodestar"))
}

fn spawn(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    let mut command = std::process::Command::new(lodestar_bin());
    command.args(args).current_dir(dir);
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("spawn lodestar")
}

fn fixture(dir: &Path) {
    std::fs::write(dir.join("main.rs"), "fn main() {}\n").expect("write");
}

#[test]
fn env_supplies_root_state_dir_and_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let state: PathBuf = dir.path().join("env-state");
    let out = spawn(
        dir.path(),
        &["index"],
        &[
            ("LODESTAR_ROOT", &dir.path().to_string_lossy()),
            ("LODESTAR_STATE_DIR", &state.to_string_lossy()),
            ("LODESTAR_LIMIT", "7"),
        ],
    );
    assert!(out.status.success(), "index via env must exit 0: {out:?}");
    assert!(state.join("index.db").is_file());
}

#[test]
fn flags_beat_env() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let right: PathBuf = dir.path().join("right");
    let wrong: PathBuf = dir.path().join("wrong");
    let out = spawn(
        dir.path(),
        &[
            "index",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &right.to_string_lossy(),
        ],
        &[("LODESTAR_STATE_DIR", &wrong.to_string_lossy())],
    );
    assert!(out.status.success(), "flag must win: {out:?}");
    assert!(right.join("index.db").is_file());
    assert!(!wrong.join("generation.json").exists());
}

#[test]
fn invalid_env_limit_is_a_usage_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let state: PathBuf = dir.path().join("state");
    let out = spawn(
        dir.path(),
        &[
            "explain",
            "--query",
            "main",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &state.to_string_lossy(),
        ],
        &[("LODESTAR_LIMIT", "many")],
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("LODESTAR_LIMIT"));
}

#[test]
fn runtime_errors_leave_stdout_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = spawn(
        dir.path(),
        &[
            "explain",
            "--query",
            "main",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &dir.path().join("missing").to_string_lossy(),
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(!out.stderr.is_empty());
}
