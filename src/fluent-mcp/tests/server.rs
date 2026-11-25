#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::source::{EmptySource, InMemorySource, KnowledgeSource, RankedHit, SourceError};
use crate::taxonomy::{NodeId, Scope, SourceDescriptor};
use std::sync::Arc;
use std::time::Duration;

fn descriptor(node: &str) -> SourceDescriptor {
    SourceDescriptor::new(NodeId::new(node), "src", vec!["code".to_string()]).expect("descriptor")
}

fn hits(node: &str, ids: &[(&str, &str, f64)]) -> Vec<RankedHit> {
    ids.iter()
        .enumerate()
        .map(|(i, (id, path, score))| RankedHit::new(&NodeId::new(node), id, path, i + 1, *score))
        .collect()
}

/// Blocking backend double: the wall-clock budget has something to
/// truncate through the server path too.
#[derive(Debug)]
struct SlowSource {
    descriptor: SourceDescriptor,
    delay: Duration,
    hits: Vec<RankedHit>,
}

impl KnowledgeSource for SlowSource {
    fn node_id(&self) -> &NodeId {
        &self.descriptor.node
    }

    fn describe(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    fn search(&self, _query: &str, _limit: usize) -> Result<Vec<RankedHit>, SourceError> {
        std::thread::sleep(self.delay);
        Ok(self.hits.clone())
    }
}

#[tokio::test]
async fn search_serves_every_registered_source() {
    let server = Server::new();
    server
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("a1", "src/a.rs", 0.9)]),
        )))
        .expect("register a");
    server
        .register(Arc::new(EmptySource::new(descriptor("b"))))
        .expect("register b");

    let outcomes = server.search("q", &Scope::all()).await.expect("search");
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].node.0, "a");
    assert_eq!(outcomes[0].hits.len(), 1);
    assert!(outcomes[1].abstained);
}

#[test]
fn duplicate_registration_fails_closed_through_server() {
    let server = Server::new();
    server
        .register(Arc::new(EmptySource::new(descriptor("a"))))
        .expect("first");
    let err = server
        .register(Arc::new(EmptySource::new(descriptor("a"))))
        .expect_err("duplicate must fail");
    assert!(matches!(err, crate::registry::RegistryError::Duplicate(_)));
}

#[tokio::test]
async fn unknown_scope_is_an_explicit_error_through_server() {
    let server = Server::new();
    let err = server
        .search("q", &Scope::node(NodeId::new("missing")))
        .await
        .expect_err("unknown scope must fail");
    assert!(matches!(err, crate::registry::RegistryError::Unknown(_)));
}

#[test]
fn describe_lists_sources_for_tool_metadata() {
    let server = Server::new();
    server
        .register(Arc::new(InMemorySource::new(descriptor("b"), vec![])))
        .expect("register b");
    server
        .register(Arc::new(InMemorySource::new(descriptor("a"), vec![])))
        .expect("register a");
    let described: Vec<String> = server.describe().iter().map(|d| d.node.0.clone()).collect();
    assert_eq!(described, vec!["a".to_string(), "b".to_string()]);
}

#[tokio::test]
async fn search_merged_orders_with_provenance() {
    let server = Server::new();
    server
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("a1", "src/a.rs", 0.1), ("a2", "src/a2.rs", 0.2)]),
        )))
        .expect("register a");
    server
        .register(Arc::new(InMemorySource::new(
            descriptor("b"),
            hits("b", &[("b1", "src/b.rs", 0.9)]),
        )))
        .expect("register b");

    let merged = server
        .search_merged("q", &Scope::all(), &NodeId::new("a"), &[])
        .await
        .expect("merged");
    let order: Vec<&str> = merged.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(order, vec!["a1", "a2", "b1"]);
    assert!(merged.iter().all(|h| !h.provenance.node.0.is_empty()));
}

#[tokio::test]
async fn per_source_timeout_truncates_through_server() {
    let server = Server::with_budgets(FanoutBudgets::new(10, Duration::from_millis(50)));
    server
        .register(Arc::new(SlowSource {
            descriptor: descriptor("slow"),
            delay: Duration::from_secs(5),
            hits: hits("slow", &[("s1", "src/s.rs", 0.9)]),
        }))
        .expect("register slow");

    let outcomes = server.search("q", &Scope::all()).await.expect("search");
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].abstained);
    assert!(outcomes[0].truncated);
}

#[test]
fn server_default_budgets_match_fanout_defaults() {
    assert_eq!(Server::new().budgets(), &FanoutBudgets::default());
}
