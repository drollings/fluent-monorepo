#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

#[test]
fn node_ids_round_trip() {
    let id = NodeId::new("rust-monorepo");
    let back: NodeId = serde_json::from_str(&serde_json::to_string(&id).unwrap()).unwrap();
    assert_eq!(id, back);
}

#[test]
fn descriptors_reject_empty_roots() {
    assert!(SourceDescriptor::new(NodeId::new("n"), "", vec!["code".to_string()]).is_err());
}

#[test]
fn scope_covers_subtree_prefix_only() {
    let node = NodeId::new("n");
    let scope = Scope::subtree(node.clone(), "src/guidance");
    assert!(scope.covers(&node, "src/guidance/src/lib.rs"));
    assert!(!scope.covers(&node, "src/router/src/lib.rs"));
    assert!(!scope.covers(&NodeId::new("other"), "src/guidance/src/lib.rs"));
    assert!(Scope::all().covers(&node, "anything/at/all.rs"));
    assert!(Scope::node(node).covers(&NodeId::new("n"), "x"));
}

#[test]
fn provenance_tags_carry_node_and_path() {
    let tag = ProvenanceTag::new(NodeId::new("cxx-kb"), "src/bridge.cpp");
    let text = format!("{tag}");
    assert!(text.contains("cxx-kb"), "{text}");
    assert!(text.contains("src/bridge.cpp"), "{text}");
}
