//! Adapter confinement: every hostile registration and every
//! out-of-root row re-run through the node. The checks are reused
//! from the sync guard (`absolute_or`, root-prefix rule), never
//! reimplemented — these tests pin the reuse, not a second rule.
//!
//! Included via `#[path]` forwarder in `adapter.rs`.

use super::*;
use guidance_core::query::ingest::ingest_text_file;
use guidance_core::query::search_db::GuidanceSearchDb;
use guidance_core::search_types::FileInfo;
use std::sync::Arc;

fn file_info(id: &str, absolute: &std::path::Path, relative: &str) -> FileInfo {
    FileInfo {
        id: id.to_string(),
        absolute_path: absolute.to_string_lossy().into_owned(),
        relative_path: relative.to_string(),
        root_path: String::new(),
        size_bytes: 128,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(guidance_core::search_types::FileKind::Code),
        format: "rust".to_string(),
        index_status: None,
    }
}

#[test]
fn register_rejects_empty_node_name() {
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let err = GuidanceNode::bound(db, None, "").expect_err("empty name must fail");
    assert!(matches!(err, AdapterError::EmptyNode));
    let err = GuidanceNode::bound(
        Arc::new(GuidanceSearchDb::open_in_memory().expect("db")),
        None,
        "   ",
    )
    .expect_err("blank name must fail");
    assert!(matches!(err, AdapterError::EmptyNode));
}

#[test]
fn register_rejects_duplicate_node_id() {
    use fluent_mcp::registry::SourceRegistry;
    let registry = SourceRegistry::new();
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let first = Arc::new(GuidanceNode::bound(db.clone(), None, "same").expect("bound"));
    GuidanceNode::register(&registry, first).expect("first");
    let second = Arc::new(GuidanceNode::bound(db, None, "same").expect("bound"));
    let err = GuidanceNode::register(&registry, second).expect_err("duplicate id must fail");
    assert!(matches!(err, AdapterError::Registry(_)));
}

#[test]
fn register_rejects_duplicate_root_under_different_id() {
    // Two node ids answering for one root would leak paths across
    // nodes (the M9 isolation seed): the second fails closed.
    use fluent_mcp::registry::SourceRegistry;
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let registry = SourceRegistry::new();
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let first = Arc::new(
        GuidanceNode::bound(db.clone(), Some(dir.path().to_path_buf()), "node-one").expect("bound"),
    );
    GuidanceNode::register(&registry, first).expect("first");
    let second = Arc::new(
        GuidanceNode::bound(db, Some(dir.path().to_path_buf()), "node-two").expect("bound"),
    );
    let err = GuidanceNode::register(&registry, second).expect_err("shared root must fail");
    assert!(matches!(err, AdapterError::DuplicateRoot(_)), "{err:?}");
}

#[test]
fn search_filters_out_of_root_hits() {
    // A stale/copied DB row pointing outside the workspace is never
    // served, however it got into the index.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let inside = dir.path().join("inside.rs");
    let text = "pub fn confinement_canary_fn() -> u64 {\n    1\n}\n";
    std::fs::write(&inside, text).expect("write");
    ingest_text_file(
        db.as_ref(),
        &file_info("inside", &inside, "inside.rs"),
        text,
        None,
        None,
    )
    .expect("ingest inside");
    let outside = dir.path().join("..").join("outside.rs");
    ingest_text_file(
        db.as_ref(),
        &file_info("outside", &outside, "../outside.rs"),
        text,
        None,
        None,
    )
    .expect("ingest outside");
    let node =
        GuidanceNode::bound(db, Some(dir.path().to_path_buf()), "confine-node").expect("bound");

    let hits = node.search("confinement_canary_fn", 10).expect("search");
    assert!(!hits.is_empty(), "in-root hit must serve");
    assert!(
        hits.iter().all(|hit| hit.id == "inside"),
        "out-of-root row filtered: {:?}",
        hits.iter().map(|hit| &hit.id).collect::<Vec<_>>()
    );
}

#[test]
fn parent_escape_path_filters_match_nothing() {
    // `..` filters resolve against indexed rows only: they match
    // nothing, error or abstain — never an escape, never a panic.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let inside = dir.path().join("inside.rs");
    std::fs::write(&inside, "pub fn escape_probe_fn() {}\n").expect("write");
    ingest_text_file(
        db.as_ref(),
        &file_info("inside", &inside, "inside.rs"),
        "pub fn escape_probe_fn() {}\n",
        None,
        None,
    )
    .expect("ingest");
    let node =
        GuidanceNode::bound(db, Some(dir.path().to_path_buf()), "escape-node").expect("bound");

    let planned = guidance_core::query::planner::QueryPlanner::plan("escape_probe_fn", false);
    let mut plan = guidance_core::query::hybrid::plan_from_query("escape_probe_fn", &planned, 10);
    plan.include_paths = Some(vec!["../evil".to_string()]);
    let result = node.recall_plan(&plan, guidance_core::query::recall::SearchMode::Fuse);
    match result {
        Ok(hits) => assert!(hits.is_empty(), "escape filter serves nothing"),
        Err(error) => assert!(
            error.is_empty(),
            "escape filter fails as empty recall, never a breakout: {error}"
        ),
    }
}

#[test]
fn workspace_less_node_serves_unfiltered_like_today() {
    // Without a configured workspace there is no root to check
    // against: hits pass through exactly as the shell serves them
    // today (degraded, labelled by the shell's freshness Unknown).
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let inside = dir.path().join("inside.rs");
    std::fs::write(&inside, "pub fn no_root_probe_fn() {}\n").expect("write");
    ingest_text_file(
        db.as_ref(),
        &file_info("inside", &inside, "inside.rs"),
        "pub fn no_root_probe_fn() {}\n",
        None,
        None,
    )
    .expect("ingest");
    let node = GuidanceNode::bound(db, None, "rootless-node").expect("bound");

    let hits = node.search("no_root_probe_fn", 10).expect("search");
    assert!(!hits.is_empty(), "workspace-less node still serves");
}

#[test]
fn lexically_unclean_workspace_still_confines() {
    // A workspace path carrying `..` cleans to the real root once:
    // in-root hits serve, out-of-root rows stay filtered.
    let dir = tempfile::tempdir().expect("tempdir");
    let sub = dir.path().join("sub");
    std::fs::create_dir_all(&sub).expect("mkdir");
    std::fs::write(sub.join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let inside = sub.join("inside.rs");
    let text = "pub fn unclean_root_probe_fn() -> u64 {\n    1\n}\n";
    std::fs::write(&inside, text).expect("write");
    ingest_text_file(
        db.as_ref(),
        &file_info("inside", &inside, "inside.rs"),
        text,
        None,
        None,
    )
    .expect("ingest");
    let unclean = dir.path().join("sub").join("..").join("sub");
    let node = GuidanceNode::bound(db, Some(unclean), "unclean-node").expect("bound");
    let hits = node.search("unclean_root_probe_fn", 10).expect("search");
    assert!(
        !hits.is_empty(),
        "in-root hit serves through a cleaned root"
    );
    assert!(
        hits.iter().all(|hit| hit.id == "inside"),
        "out-of-root rows stay filtered: {:?}",
        hits.iter().map(|hit| &hit.id).collect::<Vec<_>>()
    );
}

#[test]
fn unscoped_name_labels_never_collide_with_paths() {
    // Unscoped nodes label their root with a bare name: registering a
    // scoped node beside one never reports a duplicate root.
    use fluent_mcp::registry::SourceRegistry;
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let registry = SourceRegistry::new();
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let lonely = Arc::new(GuidanceNode::unscoped(db.clone(), "lonely"));
    GuidanceNode::register(&registry, lonely).expect("unscoped registers");
    let scoped =
        Arc::new(GuidanceNode::bound(db, Some(dir.path().to_path_buf()), "scoped").expect("bound"));
    GuidanceNode::register(&registry, scoped).expect("scoped registers beside unscoped");
    assert_eq!(registry.len(), 2);
}
