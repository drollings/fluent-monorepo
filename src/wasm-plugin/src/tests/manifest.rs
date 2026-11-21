//! Manifest invariants: package identity, lint config, dependency direction,
//! and the `unsafe` ban. The workspace relies on acyclic, leaf-ward
//! dependencies; a new crate must not introduce an upward or cyclic edge.

#[test]
fn manifest_declares_expected_package() {
    let manifest = include_str!("../../Cargo.toml");
    assert!(
        manifest.contains("name = \"fluent-wasm-plugin\""),
        "package name must stay fluent-wasm-plugin"
    );
    assert!(
        manifest.contains("[lints]") && manifest.contains("workspace = true"),
        "workspace lints must stay enabled"
    );
}

#[test]
fn manifest_keeps_dependency_direction_acyclic() {
    let manifest = include_str!("../../Cargo.toml");
    for banned in [
        "coral",
        "guidance",
        "router",
        "orator-",
        "wasm_ipc",
        "wasm-llm-tools",
    ] {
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
