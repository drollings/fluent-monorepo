//! Navigation tree: workspace → domain/crate → doc section, with
//! doc→doc link edges overlaid. Derived on load from the project cards
//! plus the verified link edges — no third manifest, so incremental
//! rebuilds inherit the card and link manifests' own convergence (only
//! changed paths rewrite). Every card is one to three reads from a
//! root; unreachable cards are reported, never hidden.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use crate::link_edges::LinkEdge;
use crate::query::search_db::ProjectCard;

/// One tree node: a card key plus its display title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavNode {
    /// Card key (`workspace:…`, `domain:…`, `crate:…`, `doc:…`).
    pub key: String,
    /// Card kind.
    pub kind: String,
    /// Card title.
    pub title: String,
}

/// The derived navigation tree: nodes plus directed child edges.
#[derive(Debug, Clone, Default)]
pub struct NavTree {
    nodes: BTreeMap<String, NavNode>,
    children: BTreeMap<String, Vec<String>>,
}

impl NavTree {
    /// Node count, for reachability arithmetic without a second BFS.
    #[must_use]
    pub fn nodes_len(&self) -> usize {
        self.nodes.len()
    }

    /// Roots: workspace cards when present, else every domain and crate
    /// card (orphan workspaces still navigate).
    #[must_use]
    pub fn roots(&self) -> Vec<&str> {
        let workspaces: Vec<&str> = self
            .nodes
            .iter()
            .filter(|(_, node)| node.kind == "workspace")
            .map(|(key, _)| key.as_str())
            .collect();
        if workspaces.is_empty() {
            self.nodes
                .iter()
                .filter(|(_, node)| node.kind == "domain" || node.kind == "crate")
                .map(|(key, _)| key.as_str())
                .collect()
        } else {
            workspaces
        }
    }

    /// Children of one card key, sorted.
    #[must_use]
    pub fn children_of(&self, key: &str) -> Vec<&str> {
        self.children
            .get(key)
            .map(|children| children.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// Breadth-first hop distances from the nearest root.
    #[must_use]
    pub fn depths(&self) -> HashMap<&str, usize> {
        let mut depths: HashMap<&str, usize> = HashMap::new();
        let mut queue = VecDeque::new();
        for root in self.roots() {
            depths.insert(root, 0);
            queue.push_back(root);
        }
        while let Some(key) = queue.pop_front() {
            let depth = depths[key];
            for child in self.children_of(key) {
                if !depths.contains_key(child) {
                    depths.insert(child, depth + 1);
                    queue.push_back(child);
                }
            }
        }
        depths
    }

    /// Deepest reachable node, in hops from its root.
    #[must_use]
    pub fn max_depth(&self) -> usize {
        self.depths().values().copied().max().unwrap_or(0)
    }

    /// Card keys no root reaches, sorted. Reported, never hidden.
    #[must_use]
    pub fn unreachable(&self) -> Vec<&str> {
        let depths = self.depths();
        let mut out: Vec<&str> = self
            .nodes
            .keys()
            .filter(|key| !depths.contains_key(key.as_str()))
            .map(String::as_str)
            .collect();
        out.sort_unstable();
        out
    }

    /// Deterministic outline: roots first, depth-indented, capped with
    /// a `+N more` tail so unbounded trees cannot flood a context.
    /// Reserves one line for the tail so the marker survives truncation.
    #[must_use]
    pub fn render_outline(&self, max_lines: usize) -> Vec<String> {
        if max_lines == 0 {
            return Vec::new();
        }
        let mut lines = Vec::new();
        let mut seen = HashSet::new();
        let mut roots = self.roots();
        roots.sort_unstable();
        for root in roots {
            render_into(self, root, 0, &mut seen, &mut lines, max_lines);
            if lines.len() >= max_lines {
                break;
            }
        }
        lines.truncate(max_lines);
        lines
    }
}

fn render_into(
    tree: &NavTree,
    key: &str,
    depth: usize,
    seen: &mut HashSet<String>,
    lines: &mut Vec<String>,
    max_lines: usize,
) {
    if lines.len() >= max_lines || !seen.insert(key.to_string()) {
        return;
    }
    let title = tree.nodes.get(key).map_or("?", |node| node.title.as_str());
    lines.push(format!("{}- {title} [{key}]", "  ".repeat(depth)));
    let mut children = tree.children_of(key);
    children.sort_unstable();
    for child in children {
        if lines.len() + 1 >= max_lines {
            lines.push(format!("+{} more", pending_count(tree, seen)));
            return;
        }
        render_into(tree, child, depth + 1, seen, lines, max_lines);
        if lines.len() >= max_lines {
            return;
        }
    }
}

fn pending_count(tree: &NavTree, seen: &HashSet<String>) -> usize {
    tree.nodes.len().saturating_sub(seen.len())
}

fn json_list(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}

/// Build the navigation tree from stored cards plus verified link
/// edges. Roots fan out to domains and crates; domains fan out to the
/// crates they name; crates fan out to doc cards sharing a code path;
/// doc cards fan out along verified doc→doc links. Pure.
#[must_use]
pub fn build_nav_tree(cards: &[ProjectCard], links: &[LinkEdge]) -> NavTree {
    let mut nodes = BTreeMap::new();
    for card in cards {
        nodes.insert(
            card.key.clone(),
            NavNode {
                key: card.key.clone(),
                kind: card.kind.clone(),
                title: card.title.clone(),
            },
        );
    }
    let mut children: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut link = |from: &str, to: &str| {
        if from != to && nodes.contains_key(from) && nodes.contains_key(to) {
            children
                .entry(from.to_string())
                .or_default()
                .insert(to.to_string());
        }
    };
    let keys_of_kind = |kind: &str| -> Vec<String> {
        nodes
            .iter()
            .filter(|(_, node)| node.kind == kind)
            .map(|(key, _)| key.clone())
            .collect()
    };
    // Roots fan out to every domain and crate card.
    for root in keys_of_kind("workspace") {
        for member in keys_of_kind("domain")
            .into_iter()
            .chain(keys_of_kind("crate"))
        {
            link(&root, &member);
        }
    }
    // Domains fan out to the crates they name in aliases.
    let by_title: HashMap<&str, String> = nodes
        .iter()
        .filter(|(_, node)| node.kind == "crate")
        .map(|(key, node)| (node.title.as_str(), key.clone()))
        .collect();
    for card in cards {
        if card.kind != "domain" {
            continue;
        }
        for alias in json_list(&card.aliases_json) {
            if let Some(key) = by_title.get(alias.as_str()) {
                link(&card.key, key);
            }
        }
    }
    // Crates fan out to doc cards sharing a code path.
    let mut crate_paths: HashMap<&str, Vec<String>> = HashMap::new();
    for card in cards {
        if card.kind == "crate" {
            crate_paths.insert(card.key.as_str(), json_list(&card.code_paths_json));
        }
    }
    for card in cards {
        if card.kind != "doc" {
            continue;
        }
        let paths = json_list(&card.code_paths_json);
        for (key, owned) in &crate_paths {
            if paths.iter().any(|path| owned.contains(path)) {
                link(key, &card.key);
            }
        }
    }
    // Doc cards fan out along verified doc→doc links.
    let first_card_of_doc = |source_path: &str| -> Option<String> {
        let mut keys: Vec<&str> = cards
            .iter()
            .filter(|card| card.kind == "doc" && card.source_path == source_path)
            .map(|card| card.key.as_str())
            .collect();
        if keys.is_empty() {
            return None;
        }
        // Preamble is the document entry; otherwise deterministic
        // fallback, never a guess about section order.
        if let Some(pre) = keys.iter().find(|key| key.ends_with("#preamble")) {
            return Some(pre.to_string());
        }
        keys.sort_unstable();
        keys.into_iter().next().map(str::to_string)
    };
    for edge in links {
        if !edge.status.is_verified() {
            continue;
        }
        let from_key = format!("doc:{}", edge.from);
        let to_key = match &edge.to_anchor {
            Some(anchor) => format!("doc:{}#{anchor}", edge.to),
            None => match first_card_of_doc(&edge.to) {
                Some(key) => key,
                None => continue,
            },
        };
        link(&from_key, &to_key);
    }
    NavTree {
        nodes,
        children: children
            .into_iter()
            .map(|(key, set)| (key, set.into_iter().collect()))
            .collect(),
    }
}

#[cfg(test)]
#[path = "../../tests/nav_tree.rs"]
mod tests;
