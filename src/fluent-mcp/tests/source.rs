#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn descriptor() -> crate::taxonomy::SourceDescriptor {
    crate::taxonomy::SourceDescriptor::new(
        crate::taxonomy::NodeId::new("test-node"),
        "src",
        vec!["code".to_string()],
    )
    .expect("descriptor")
}

#[test]
fn in_memory_source_serves_canned_hits_in_order() {
    let source = InMemorySource::new(
        descriptor(),
        vec![
            RankedHit::new(
                &crate::taxonomy::NodeId::new("test-node"),
                "a",
                "src/a.rs",
                1,
                0.9,
            ),
            RankedHit::new(
                &crate::taxonomy::NodeId::new("test-node"),
                "b",
                "src/b.rs",
                2,
                0.5,
            ),
        ],
    );
    let hits = source.search("anything", 10).expect("search");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, "a");
    assert_eq!(hits[0].provenance.node.0, "test-node");
    assert_eq!(hits[0].provenance.source_path, "src/a.rs");
}

#[test]
fn in_memory_source_honors_limit_and_empty_query() {
    let source = InMemorySource::new(
        descriptor(),
        vec![
            RankedHit::new(
                &crate::taxonomy::NodeId::new("test-node"),
                "a",
                "src/a.rs",
                1,
                0.9,
            ),
            RankedHit::new(
                &crate::taxonomy::NodeId::new("test-node"),
                "b",
                "src/b.rs",
                2,
                0.5,
            ),
        ],
    );
    assert_eq!(source.search("anything", 1).expect("search").len(), 1);
    assert!(source.search("", 10).expect("empty").is_empty());
}

#[test]
fn empty_source_abstains_explicitly() {
    // The abstention path is a first-class source, not a None: an
    // emptied node contributes a marked abstention downstream.
    let source = EmptySource::new(descriptor());
    let hits = source.search("anything", 10).expect("search");
    assert!(hits.is_empty(), "abstains with empty, never junk");
    assert_eq!(source.node_id().0, "test-node");
}

#[test]
fn second_implementation_keeps_dyn_honest() {
    // No single-implementation `dyn`: two sources share the trait from
    // day one, so the vtable boundary is earned, not speculative.
    fn is_source(_: &dyn KnowledgeSource) {}
    is_source(&InMemorySource::new(descriptor(), vec![]));
    is_source(&EmptySource::new(descriptor()));
}
