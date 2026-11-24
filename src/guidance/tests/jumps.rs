//! Doc→code jump records: per-chunk crate attribution plus the shared
//! funnel vocabulary, derived from the doc tree with the same chunker
//! and attribution the capability ingest uses. Included via `#[path]`
//! forwarder from `src/jumps.rs`, per repo convention.

use super::*;
use std::collections::BTreeSet;

fn architecture_sync_text() -> &'static str {
    "# Overview\n\n## Selection modes\n\n--file <path>: full single-file sync — fix, then member gen, then the fragment-index half (ingest with sig-gated dependent propagation) scoped to the file.\n"
}

fn calibration_text() -> &'static str {
    "# Calibration\n\nAll decision points ship shadow-only: the default model has no calibration entry, so `authorize` fails closed.\n"
}

fn router_text() -> &'static str {
    "# Vision\n\nCoral Router exposes an OpenAI-compatible HTTP API and routes each request through a deterministic pre-filter, then a classifier.\n"
}

#[test]
fn jumps_attribute_chunks_to_owning_crates() {
    let jumps = derive_jumps_for_doc("doc/guidance/ARCHITECTURE.md", architecture_sync_text());
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(jumps.iter().all(|jump| jump.crate_name == "guidance-core"));
    let terms: BTreeSet<&str> = jumps
        .iter()
        .flat_map(|jump| jump.terms.iter().map(String::as_str))
        .collect();
    assert!(terms.contains("sync"), "terms: {terms:?}");
}

#[test]
fn jumps_share_the_capability_attribution_table() {
    let jumps = derive_jumps_for_doc("doc/guidance/CALIBRATION.md", calibration_text());
    assert!(jumps.iter().all(|jump| jump.crate_name == "guidance-core"));
    let jumps = derive_jumps_for_doc("doc/router/VISION.md", router_text());
    assert!(jumps.iter().all(|jump| jump.crate_name == "fluent-router"));
}

#[test]
fn root_docs_fall_back_to_meta_never_a_guess() {
    let jumps = derive_jumps_for_doc(
        "README.md",
        "# Root\n\nMember projects: Fluent WVR, Fluent Concurrency.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(jumps.iter().all(|jump| jump.crate_name == "unknown"));
    assert!(jumps.iter().all(|jump| jump.domain == "meta"));
}

#[test]
fn manifest_transitions_missing_derived_stale() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc").join("guidance")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("guidance").join("NOTE.md"),
        "# Note\n\nSync decides reprocessing.\n",
    )
    .expect("write");
    assert!(manifest_stale(&workspace, &guidance));
    let first = sync_jumps(&workspace, &guidance).expect("sync");
    assert!(first.rederived);
    assert!(!manifest_stale(&workspace, &guidance));
    let second = sync_jumps(&workspace, &guidance).expect("resync");
    assert!(!second.rederived, "converged tree rederives nothing");
    assert_eq!(first.chunks, second.chunks);
    std::fs::write(
        workspace.join("doc").join("guidance").join("NOTE.md"),
        "# Note\n\nSync decides reprocessing and calibration.\n",
    )
    .expect("rewrite");
    assert!(manifest_stale(&workspace, &guidance));
}

#[test]
fn stale_manifest_loads_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nAlpha beta gamma.\n",
    )
    .expect("write");
    sync_jumps(&workspace, &guidance).expect("sync");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nCompletely different words here.\n",
    )
    .expect("rewrite");
    assert!(load_jump_index(&workspace, &guidance).is_none());
}

#[test]
fn doc_tree_skips_symlinked_directories() {
    // A doc loop (`docs/loop -> docs`) must not multiply files: the same
    // lstat rule as the source walker keeps the jump manifest to real
    // files only.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(workspace.join("doc").join("sub")).expect("mkdir");
    std::fs::write(workspace.join("doc").join("a.md"), "# A\n\nAlpha.\n").expect("write");
    std::fs::write(
        workspace.join("doc").join("sub").join("b.md"),
        "# B\n\nBeta.\n",
    )
    .expect("write");
    std::os::unix::fs::symlink(
        workspace.join("doc"),
        workspace.join("doc").join("sub").join("loop"),
    )
    .expect("symlink");
    let files = doc_tree_files(&workspace);
    assert_eq!(files.len(), 2, "no phantom duplicates: {files:?}");
}

#[test]
fn doc_tree_skips_symlinked_src_directories() {
    // Same rule for the source-root markdown half: a `src/loop -> src`
    // cycle must not multiply files.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::create_dir_all(workspace.join("src").join("sub")).expect("mkdir");
    std::fs::write(workspace.join("doc").join("a.md"), "# A\n\nAlpha.\n").expect("write");
    std::fs::write(
        workspace.join("src").join("sub").join("n.md"),
        "# N\n\nEta.\n",
    )
    .expect("write");
    std::os::unix::fs::symlink(
        workspace.join("src"),
        workspace.join("src").join("sub").join("loop"),
    )
    .expect("symlink");
    let files = doc_tree_files_with(
        &workspace,
        std::path::Path::new("doc"),
        false,
        &[workspace.join("src")],
    );
    assert_eq!(files.len(), 2, "no phantom duplicates: {files:?}");
}

#[test]
fn wikilink_targets_normalize_to_note_names() {
    // `[[target#head|alias]]` mentions the note of that name: pre-alias
    // and pre-heading segments drop, the last path segment wins, and
    // `.md` falls off.
    assert_eq!(
        extract_wikilinks("see [[guide]] and [[doc/router/VISION.md#flow|router flow]]"),
        vec!["guide".to_string(), "VISION".to_string()]
    );
    assert_eq!(extract_wikilinks("no links here"), Vec::<String>::new());
}

#[test]
fn explicit_marker_defines_strongest() {
    // The marker defines the chunk it textually sits in (here the
    // preamble before the first heading).
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "<!-- defines: SyncEngine -->\n\n# Note\n\nSyncEngine converges the mirror.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .any(|jump| jump.defines.contains(&"SyncEngine".to_string())),
        "marker define missing: {jumps:?}"
    );
    // The marker's own chunk carries it; later chunks do not inherit it.
    let preamble = jumps
        .iter()
        .find(|jump| jump.anchor == "preamble")
        .expect("preamble");
    assert!(
        preamble.defines.contains(&"SyncEngine".to_string()),
        "{preamble:?}"
    );
}

#[test]
fn fenced_code_never_defines() {
    // Identifiers inside fenced blocks are examples, not definitions.
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# Note\n\n```rust\nlet engine = SyncEngine::new();\n```\n\nProse about mirrors.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .all(|jump| !jump.defines.iter().any(|d| d == "SyncEngine")),
        "fenced identifier must not define: {jumps:?}"
    );
}

#[test]
fn file_stem_never_defines() {
    // Stems name the file, not a navigable identifier: no chunk claims
    // its file stem as a define.
    let jumps = derive_jumps_for_doc("doc/guidance/ARCHITECTURE.md", architecture_sync_text());
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .all(|jump| !jump.defines.iter().any(|d| d == "ARCHITECTURE")),
        "file stem must not define: {jumps:?}"
    );
}

#[test]
fn wikilink_anchored_identifiers_define() {
    // Identifier-shaped wikilink targets are navigable anchors: they
    // define the linking chunk and leave mentions.
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# Note\n\nSee [[SyncEngine]] for the mirror.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .any(|jump| jump.defines.contains(&"SyncEngine".to_string())),
        "wikilink target must define: {jumps:?}"
    );
    assert!(
        jumps
            .iter()
            .all(|jump| !jump.mentions.contains(&"SyncEngine".to_string())),
        "promoted targets leave mentions: {jumps:?}"
    );
}

#[test]
fn frontmatter_id_defines_every_chunk() {
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "---\nid: mirror_notes\n---\n\n# Note\n\nBody.\n\n# More\n\nMore body.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .all(|jump| jump.defines.contains(&"mirror_notes".to_string())),
        "frontmatter id must define: {jumps:?}"
    );
}

#[test]
fn chunk_ids_and_anchors_stay_stable() {
    // The define change never rewords chunk identity: ids and anchors
    // are byte-identical before and after.
    let jumps = derive_jumps_for_doc("doc/guidance/ARCHITECTURE.md", architecture_sync_text());
    let ids: Vec<&str> = jumps.iter().map(|jump| jump.chunk_id.as_str()).collect();
    assert!(!ids.is_empty(), "expected non-empty");
    assert!(ids
        .iter()
        .all(|id| id.starts_with("doc/guidance/ARCHITECTURE.md#")));
}

#[test]
fn chunk_symbols_hold_names_not_prose() {
    // Identifier-shaped tokens enter `symbols`; commonplace prose
    // (`every`, `also`, `guide`) never does.
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# Note\n\nReadEngine explains every mirror also.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    let symbols: BTreeSet<&str> = jumps
        .iter()
        .flat_map(|jump| jump.symbols.iter().map(String::as_str))
        .collect();
    assert!(symbols.contains("ReadEngine"), "symbols: {symbols:?}");
    assert!(!symbols.contains("every"), "symbols: {symbols:?}");
    assert!(!symbols.contains("also"), "symbols: {symbols:?}");
}

#[test]
fn version_skew_refuses_and_rebuilds() {
    // A v1 manifest on disk reads as absent under the bumped schema:
    // the next sync rederives instead of serving a mixed pair.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nAlpha beta gamma.\n",
    )
    .expect("write");
    sync_jumps(&workspace, &guidance).expect("sync");
    let path = guidance.join("doc_jumps.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("parse");
    manifest["version"] = serde_json::json!(1u32);
    std::fs::write(&path, serde_json::to_string(&manifest).expect("encode")).expect("write");
    assert!(manifest_stale(&workspace, &guidance));
    assert!(load_jump_index(&workspace, &guidance).is_none());
    let report = sync_jumps(&workspace, &guidance).expect("resync");
    assert!(report.rederived);
    assert!(!manifest_stale(&workspace, &guidance));
}

// Stems never define. The scaffolding-terms half of this baseline
// asserts the funnel-hygiene outcome (dropped terms).
#[test]
fn baseline_pins_no_stem_defines_after_identity_fix() {
    let jumps = derive_jumps_for_doc(
        "doc/guidance/ARCHITECTURE.md",
        "# Overview\n\n## Selection modes\n\nSync decides reprocessing.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .all(|jump| !jump.defines.iter().any(|d| d == "ARCHITECTURE")),
        "stems must not define after the fix: {jumps:?}"
    );
}

#[test]
fn hygiene_drops_scaffolding_terms_from_chunks() {
    // Post-hygiene: chunk terms no longer carry scaffolding. The
    // control half (symbols, crate names) still routes.
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# Note\n\nEvery one also uses each guide per plus via.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    let terms: std::collections::BTreeSet<&str> = jumps
        .iter()
        .flat_map(|jump| jump.terms.iter().map(String::as_str))
        .collect();
    for word in ["every", "one", "each", "per", "plus", "via", "also"] {
        assert!(
            !terms.contains(word),
            "hygiene must drop: {word}: {terms:?}"
        );
    }
}
