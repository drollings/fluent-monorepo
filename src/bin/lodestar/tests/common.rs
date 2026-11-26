//! Shared hermetic scaffold for the binary e2e targets: built-binary
//! path, process spawn, stdout decoding. One copy — e2e targets compose
//! this instead of redefining it. Wired per target via
//! `#[path = "common.rs"] mod common;`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Path to the built `lodestar` binary under test.
#[must_use]
pub fn lodestar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lodestar"))
}

/// Spawn the built binary with `args` in `dir`.
pub fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(lodestar_bin())
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn lodestar")
}

/// Decode a spawned process's stdout.
#[must_use]
pub fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}
