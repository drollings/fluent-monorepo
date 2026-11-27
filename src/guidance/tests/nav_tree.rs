//! Navigation-tree tests: hop guarantees over cards plus verified
//! links, unreachable reporting, deterministic outlines, and gap/link
//! filtering. Included via `#[path]` forwarder, per repo convention.
//! Hermetic: hand-built cards, no index.

use super::*;
use crate::link_edges::{LinkEdge, LinkStatus};
use crate::query::search_db::ProjectCard;

fn card(key: &str, kind: &str, title: &str, aliases: &[&str], code_paths: &[&str]) -> ProjectCard {
    ProjectCard {
        key: key.to_string(),
        kind: kind.to_string(),
        title: title.to_string(),
        body: format!("# {title}"),
        source_path: "README.md".to_string(),
        anchor: String::new(),
        aliases_json: serde_json::to_string(&aliases).expect("aliases"),
        code_paths_json: serde_json::to_string(&code_paths).expect("paths"),
        symbols_json: "[]".to_string(),
        content_hash: "aaa".to_string(),
        generated_at: 0,
    }
}

fn doc_card(key: &str, source: &str, code_paths: &[&str]) -> ProjectCard {
    ProjectCard {
        key: key.to_string(),
        kind: "doc".to_string(),
        title: key.to_string(),
        body: "body".to_string(),
        source_path: source.to_string(),
        anchor: String::new(),
        aliases_json: "[]".to_string(),
        code_paths_json: serde_json::to_string(&code_paths).expect("paths"),
        symbols_json: "[]".to_string(),
        content_hash: "aaa".to_string(),
        generated_at: 0,
    }
}

fn verified(from: &str, to: &str, anchor: Option<&str>) -> LinkEdge {
    LinkEdge {
        from: from.to_string(),
        to: to.to_string(),
        to_anchor: anchor.map(str::to_string),
        status: LinkStatus::Verified,
    }
}

fn gap(from: &str, to: &str) -> LinkEdge {
    LinkEdge {
        from: from.to_string(),
        to: to.to_string(),
        to_anchor: None,
        status: LinkStatus::Gap {
            reason: "anchor-missing: live doc has no such section".to_string(),
        },
    }
}

fn workspace_tree() -> (Vec<ProjectCard>, Vec<LinkEdge>) {
    let cards = vec![
        card("workspace:ws", "workspace", "ws", &[], &[]),
        card("domain:core", "domain", "core", &["guidance-core"], &[]),
        card(
            "crate:guidance-core",
            "crate",
            "guidance-core",
            &["guidance-core"],
            &["src/guidance"],
        ),
        doc_card("doc:doc/a.md#preamble", "doc/a.md", &["src/guidance"]),
        doc_card("doc:doc/b.md#preamble", "doc/b.md", &["src/other"]),
    ];
    let links = vec![verified("doc/a.md#preamble", "doc/b.md", Some("preamble"))];
    (cards, links)
}

#[test]
fn every_card_is_within_three_hops() {
    let (cards, links) = workspace_tree();
    let tree = build_nav_tree(&cards, &links);
    let depths = tree.depths();
    for card in &cards {
        let depth = depths.get(card.key.as_str()).copied();
        assert!(depth.is_some_and(|d| d <= 3), "{}: {depth:?}", card.key);
    }
    assert!(tree.unreachable().is_empty());
    assert!(tree.max_depth() <= 3);
}

#[test]
fn gaps_never_become_edges_and_unlinked_cards_report() {
    let (mut cards, mut links) = workspace_tree();
    links.push(gap("doc/a.md#preamble", "doc/b.md"));
    cards.push(doc_card(
        "doc:doc/lonely.md#preamble",
        "doc/lonely.md",
        &["src/nowhere"],
    ));
    let tree = build_nav_tree(&cards, &links);
    let lonely: Vec<&str> = tree.unreachable();
    assert_eq!(lonely, vec!["doc:doc/lonely.md#preamble"]);
    // The gap adds no second edge: b stays reachable only via the
    // verified link.
    assert!(tree.depths().contains_key("doc:doc/b.md#preamble"));
}

#[test]
fn outlines_are_deterministic_and_capped() {
    let (cards, links) = workspace_tree();
    let tree = build_nav_tree(&cards, &links);
    let first = tree.render_outline(100);
    let second = tree.render_outline(100);
    assert_eq!(first, second);
    assert!(first.iter().any(|line| line.contains("workspace:ws")));
    let capped = tree.render_outline(2);
    assert!(capped.len() <= 3, "{capped:?}");
}

#[test]
fn anchorless_links_resolve_to_the_docs_first_card() {
    let cards = vec![
        card("workspace:ws", "workspace", "ws", &[], &[]),
        card("crate:c", "crate", "c", &["c"], &["src/c"]),
        doc_card("doc:doc/d.md#zeta", "doc/d.md", &["src/c"]),
        doc_card("doc:doc/d.md#alpha", "doc/d.md", &["src/c"]),
        doc_card("doc:doc/e.md#preamble", "doc/e.md", &["src/c"]),
    ];
    let links = vec![verified("doc/e.md#preamble", "doc/d.md", None)];
    let tree = build_nav_tree(&cards, &links);
    // Deterministic fallback, not a guess about document order.
    let children = tree.children_of("doc:doc/e.md#preamble");
    assert_eq!(children, vec!["doc:doc/d.md#alpha"]);
}

#[test]
fn anchorless_prefers_preamble_over_alpha() {
    let cards = vec![
        card("workspace:ws", "workspace", "ws", &[], &[]),
        card("crate:c", "crate", "c", &["c"], &["src/c"]),
        doc_card("doc:doc/d.md#zeta", "doc/d.md", &["src/c"]),
        doc_card("doc:doc/d.md#alpha", "doc/d.md", &["src/c"]),
        doc_card("doc:doc/d.md#preamble", "doc/d.md", &["src/c"]),
    ];
    let links = vec![verified("doc/d.md#zeta", "doc/d.md", None)];
    let tree = build_nav_tree(&cards, &links);
    assert!(
        tree.children_of("doc:doc/d.md#zeta")
            .contains(&"doc:doc/d.md#preamble")
    );
}
