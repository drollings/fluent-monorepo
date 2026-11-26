//! Gate-presence contract: the five component gates resolve.
//! Hermetic except for invoking the repo `make` in dry-run mode
//! (prints recipes, executes nothing).

use std::path::PathBuf;
use std::process::Command;

/// Repo root, derived from this package's manifest dir
/// (`src/bin/lodestar` → three ancestors up).
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("workspace root above src/bin/lodestar")
        .to_path_buf()
}

#[test]
fn all_five_gates_resolve() {
    for target in [
        "lodestar-format",
        "lodestar-lint",
        "lodestar-smoke",
        "lodestar-test",
        "lodestar-soak",
    ] {
        let out = Command::new("make")
            .arg("-n")
            .arg(target)
            .current_dir(workspace_root())
            .output()
            .expect("spawn make -n");
        assert!(
            out.status.success(),
            "make target {target} must resolve: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
