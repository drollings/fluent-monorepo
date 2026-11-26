//! `--help` contract: stable usage text for agents and humans.
//! Hermetic: runs the built binary; asserts stable substrings
//! (never byte-exact: clap wraps to terminal width).

#[path = "common.rs"]
mod common;

use common::{lodestar_bin, run, stdout};
use std::process::Command;

#[test]
fn help_lists_usage_and_options() {
    let out = Command::new(lodestar_bin())
        .arg("--help")
        .output()
        .expect("spawn lodestar --help");
    assert!(out.status.success(), "--help must exit 0: {out:?}");
    let text = stdout(&out);
    for needle in ["lodestar", "Usage:", "--help", "--version"] {
        assert!(text.contains(needle), "missing {needle} in:\n{text}");
    }
}

#[test]
fn no_args_prints_description() {
    let dir = std::env::temp_dir();
    let out = run(&dir, &[]);
    assert!(out.status.success(), "bare run must exit 0: {out:?}");
    let text = stdout(&out);
    for needle in ["Monorepo-native", "code intelligence"] {
        assert!(text.contains(needle), "missing {needle} in:\n{text}");
    }
}
