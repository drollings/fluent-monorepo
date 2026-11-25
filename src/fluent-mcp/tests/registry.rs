#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::source::{EmptySource, InMemorySource};
use crate::taxonomy::{NodeId, SourceDescriptor};
use std::sync::Arc;

fn descriptor(node: &str) -> SourceDescriptor {
    SourceDescriptor::new(NodeId::new(node), "src", vec!["code".to_string()]).expect("descriptor")
}

#[test]
fn duplicate_registration_fails_closed() {
    // Fail-closed, never a panic: a duplicate name is a config error
    // the operator can fix, not a programming error to crash on.
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(descriptor("a"), vec![])))
        .expect("first");
    let err = registry
        .register(Arc::new(EmptySource::new(descriptor("a"))))
        .expect_err("duplicate must fail");
    assert!(matches!(err, RegistryError::Duplicate(_)));
    assert_eq!(registry.len(), 1);
}

#[test]
fn unknown_source_is_an_explicit_error_never_a_default() {
    let registry = SourceRegistry::new();
    let Err(err) = registry.get(&NodeId::new("missing")) else {
        panic!("unknown must fail")
    };
    assert!(matches!(err, RegistryError::Unknown(_)));
}

#[test]
fn registry_lists_every_source_once() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(descriptor("b"), vec![])))
        .expect("b");
    registry
        .register(Arc::new(EmptySource::new(descriptor("a"))))
        .expect("a");
    let mut names: Vec<String> = registry
        .sources()
        .iter()
        .map(|s| s.node_id().0.clone())
        .collect();
    names.sort();
    assert_eq!(names, vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn registry_backstops_empty_node_identity() {
    // A descriptor built before validation existed (struct literal,
    // bypassing the constructor) still cannot register: the registry
    // backstops the empty node id even from a hand-built descriptor.
    let registry = SourceRegistry::new();
    let bypassed = crate::taxonomy::SourceDescriptor {
        node: NodeId(String::new()),
        name: "src".to_string(),
        root: "src".to_string(),
        kinds: vec!["code".to_string()],
        languages: Vec::new(),
    };
    let err = registry
        .register(Arc::new(EmptySource::new(bypassed)))
        .expect_err("empty node must fail");
    assert!(
        matches!(err, RegistryError::EmptyNode),
        "backstop with a name: {err}"
    );
    assert!(registry.is_empty(), "refused registration leaves no row");
}
