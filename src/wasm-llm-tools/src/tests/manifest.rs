//! Manifest invariants: package identity, lint config, dependency direction,
//! and the `unsafe` ban. This crate consumes decision, search, and plugin
//! primitives; it must never be imported by the shared crates it builds on,
//! and must never reach up into products or the retired IPC crate.

#[test]
fn manifest_declares_expected_package() {
    let manifest = include_str!("../../Cargo.toml");
    assert!(
        manifest.contains("name = \"wasm-llm-tools\""),
        "package name must stay wasm-llm-tools"
    );
    assert!(
        manifest.contains("[lints]") && manifest.contains("workspace = true"),
        "workspace lints must stay enabled"
    );
}

#[test]
fn manifest_keeps_dependency_direction_acyclic() {
    let manifest = include_str!("../../Cargo.toml");
    for banned in ["coral", "guidance", "router", "orator-", "wasm_ipc"] {
        assert!(
            !manifest.contains(banned),
            "dependency direction must stay acyclic: found {banned:?}"
        );
    }
}

#[test]
fn crate_root_forbids_unsafe() {
    let lib = include_str!("../lib.rs");
    assert!(
        lib.contains("#![forbid(unsafe_code)]"),
        "new crates must forbid unsafe"
    );
}
