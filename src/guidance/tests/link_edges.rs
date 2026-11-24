//! Doc link-graph tests: inline link extraction, workspace-relative
//! resolution with confinement, anchor verification with labelled gaps,
//! and manifest convergence. Included via `#[path]` forwarder, per repo
//! convention. Hermetic: tempdir workspaces only.

use super::*;

#[test]
fn inline_links_extracted_external_and_fragment_skipped() {
    let links = extract_markdown_links(
        "See [vision](VISION.md#flow) and [site](https://example.com/x) and [frag](#local) and ![img](pic.png).",
    );
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].target, "VISION.md");
    assert_eq!(links[0].anchor.as_deref(), Some("flow"));
}

#[test]
fn relative_targets_resolve_against_linking_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path();
    assert_eq!(
        resolve_link_target(workspace, "doc/guidance/NOTE.md", "../router/VISION.md"),
        Some("doc/router/VISION.md".to_string())
    );
    assert_eq!(
        resolve_link_target(workspace, "README.md", "doc/guidance/VISION.md"),
        Some("doc/guidance/VISION.md".to_string())
    );
}

#[test]
fn escape_and_non_markdown_targets_refuse() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path();
    assert!(resolve_link_target(workspace, "doc/a.md", "../../../../etc/passwd").is_none());
    assert!(resolve_link_target(workspace, "doc/a.md", "/abs/path.md").is_none());
    assert!(resolve_link_target(workspace, "doc/a.md", "image.png").is_none());
}

#[test]
fn sync_verifies_edges_and_labels_gaps() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc").join("router")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("router").join("VISION.md"),
        "# Vision\n\n## Flow\n\nPackets flow.\n",
    )
    .expect("write");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nSee [flow](router/VISION.md#vision-flow), [gone](router/VISION.md#missing), and [lost](nope.md).\n",
    )
    .expect("write");
    let report = sync_link_edges(&workspace, &guidance).expect("sync");
    assert!(report.rederived);
    assert_eq!(report.edges, 3, "{report:?}");
    assert_eq!(report.gaps, 2, "{report:?}");
    let index = load_link_edges(&workspace, &guidance).expect("load");
    let verified: Vec<_> = index
        .all_rows()
        .into_iter()
        .filter(|e| e.status.is_verified())
        .collect();
    assert_eq!(verified.len(), 1, "{index:?}");
    assert_eq!(verified[0].to, "doc/router/VISION.md");
    assert_eq!(verified[0].to_anchor.as_deref(), Some("vision-flow"));
    let second = sync_link_edges(&workspace, &guidance).expect("resync");
    assert!(!second.rederived, "converged tree rederives nothing");
}

#[test]
fn fixture_targets_become_excluded_gaps_never_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::create_dir_all(workspace.join("doc").join("fixtures")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("fixtures").join("note.md"),
        "# Fixture\n\nBody.\n",
    )
    .expect("write");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nSee [fix](fixtures/note.md).\n",
    )
    .expect("write");
    sync_link_edges(&workspace, &guidance).expect("sync");
    let index = load_link_edges(&workspace, &guidance).expect("load");
    let rows = index.all_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(!rows[0].status.is_verified(), "{rows:?}");
}

#[test]
fn stale_manifest_loads_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(workspace.join("doc").join("a.md"), "# A\n\nAlpha.\n").expect("write");
    sync_link_edges(&workspace, &guidance).expect("sync");
    std::fs::write(workspace.join("doc").join("b.md"), "# B\n\nBeta.\n").expect("write");
    assert!(load_link_edges(&workspace, &guidance).is_none());
}

#[test]
fn renamed_section_flips_edge_to_gap_on_resync() {
    // A verified edge that later drifts (section renamed) must
    // reconverge to a labelled gap, never a stale verified edge.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("target.md"),
        "# Target\n\n## Flow\n\nBody.\n",
    )
    .expect("write");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nSee [flow](target.md#target-flow).\n",
    )
    .expect("write");
    sync_link_edges(&workspace, &guidance).expect("sync");
    let before = load_link_edges(&workspace, &guidance).expect("load");
    assert!(
        before.all_rows().iter().all(|e| e.status.is_verified()),
        "{before:?}"
    );
    std::fs::write(
        workspace.join("doc").join("target.md"),
        "# Target\n\n## Current\n\nBody.\n",
    )
    .expect("rewrite");
    assert!(manifest_stale(&workspace, &guidance));
    let report = sync_link_edges(&workspace, &guidance).expect("resync");
    assert!(report.rederived);
    assert_eq!(report.gaps, 1, "{report:?}");
    let after = load_link_edges(&workspace, &guidance).expect("load");
    assert!(!after.all_rows()[0].status.is_verified(), "{after:?}");
}

#[test]
fn external_references_never_become_edges() {
    // Links that refuse resolution (workspace escapes, non-markdown,
    // absolute paths) are skipped, not stored; a confined-but-missing
    // target becomes a labelled gap, never a verified edge.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nSee [x](../../escape.md) and [y](pic.png) and [z](/abs.md) and [w](missing.md).\n",
    )
    .expect("write");
    let report = sync_link_edges(&workspace, &guidance).expect("sync");
    assert_eq!(report.edges, 1, "{report:?}");
    assert_eq!(report.gaps, 1, "{report:?}");
    let after = load_link_edges(&workspace, &guidance).expect("load");
    assert!(
        after.all_rows().iter().all(|e| !e.status.is_verified()),
        "{after:?}"
    );
}

#[test]
fn slug_anchor_resolves_raw_heading() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("doc")).expect("mkdir");
    std::fs::write(ws.join("doc").join("a.md"), "# My Section\n\nbody\n").expect("write");
    std::fs::write(
        ws.join("doc").join("b.md"),
        "# B\n\nsee [a](a.md#My_Section)\n",
    )
    .expect("write");
    let gdir = dir.path().join(".guidance");
    let report = sync_link_edges(ws, &gdir).expect("sync");
    assert_eq!(report.gaps, 0, "raw heading must verify via slug");
    let index = load_link_edges(ws, &gdir).expect("load");
    assert!(!index.all_rows().is_empty());
}

#[test]
fn symlink_target_becomes_gap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("doc")).expect("mkdir");
    std::fs::write(ws.join("outside.md"), "# O\n\nbody\n").expect("write");
    std::os::unix::fs::symlink(ws.join("outside.md"), ws.join("doc").join("link.md"))
        .expect("symlink");
    std::fs::write(ws.join("doc").join("b.md"), "# B\n\nsee [l](link.md)\n").expect("write");
    let gdir = dir.path().join(".guidance");
    let report = sync_link_edges(ws, &gdir).expect("sync");
    assert!(report.gaps >= 1, "symlink escape must gap: {report:?}");
}

#[test]
fn wikilinks_resolve_to_verified_edges() {
    // Post-v2: a unique-stem `[[target]]` becomes a verified edge, not
    // a dropped mention.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("target.md"),
        "# Target\n\nBody.\n",
    )
    .expect("write");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nSee [[target]] and nothing else.\n",
    )
    .expect("write");
    let report = sync_link_edges(&workspace, &guidance).expect("sync");
    assert_eq!(report.edges, 1, "wikilink must edge: {report:?}");
    assert_eq!(report.gaps, 0, "{report:?}");
    let index = load_link_edges(&workspace, &guidance).expect("load");
    let rows = index.all_rows();
    assert!(rows.iter().all(|e| e.status.is_verified()), "{rows:?}");
    assert_eq!(rows[0].to, "doc/target.md");
}

#[test]
fn wikilink_missing_and_ambiguous_become_gaps_never_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc").join("one")).expect("mkdir");
    std::fs::create_dir_all(workspace.join("doc").join("two")).expect("mkdir");
    for dir_name in ["one", "two"] {
        std::fs::write(
            workspace.join("doc").join(dir_name).join("dup.md"),
            "# Dup\n\nBody.\n",
        )
        .expect("write");
    }
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nSee [[ghost]] and [[dup]].\n",
    )
    .expect("write");
    let report = sync_link_edges(&workspace, &guidance).expect("sync");
    assert_eq!(report.edges, 2, "{report:?}");
    assert_eq!(
        report.gaps, 2,
        "missing and ambiguous stay gaps: {report:?}"
    );
    let index = load_link_edges(&workspace, &guidance).expect("load");
    assert!(
        index.all_rows().iter().all(|e| !e.status.is_verified()),
        "{index:?}"
    );
}

#[test]
fn wikilink_fixture_targets_are_excluded_gaps() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc").join("fixtures")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("fixtures").join("note.md"),
        "# Fixture\n\nBody.\n",
    )
    .expect("write");
    std::fs::write(workspace.join("doc").join("a.md"), "# A\n\nSee [[note]].\n").expect("write");
    sync_link_edges(&workspace, &guidance).expect("sync");
    let index = load_link_edges(&workspace, &guidance).expect("load");
    assert_eq!(index.all_rows().len(), 1);
    assert!(!index.all_rows()[0].status.is_verified());
}

#[test]
fn prose_brackets_images_and_external_urls_never_edge() {
    // Control group: prose `[brackets]`, images, external URLs, and
    // absolute paths produce no edges at all — the v2 producer only
    // fires on `[[…]]` targets and `[text](target)` links.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nProse [brackets] and ![img](pic.png) and [site](https://example.com/x) and [abs](/abs.md).\n",
    )
    .expect("write");
    let report = sync_link_edges(&workspace, &guidance).expect("sync");
    assert_eq!(report.edges, 0, "control group must not edge: {report:?}");
}
