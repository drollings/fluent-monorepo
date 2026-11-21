//! Purpose gate: kind-exact placement (task-value, not confidence).
//!
//! High similarity never overrides kind: image-into-text rejects even at
//! 0.99. Local parent-map narrowing covers declared edges only; the DAG
//! hierarchy index takes over this check when its seam lands.

use std::collections::{HashMap, HashSet};

/// Media kinds for typed slots (exact match, never fuzzy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Text,
    Image,
    Audio,
    Video,
    Tabular,
    Code,
}

impl MediaKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "text" => Some(Self::Text),
            "image" => Some(Self::Image),
            "audio" => Some(Self::Audio),
            "video" => Some(Self::Video),
            "tabular" | "table" => Some(Self::Tabular),
            "code" => Some(Self::Code),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Tabular => "tabular",
            Self::Code => "code",
        }
    }
}

/// Kind-exact gate with optional hierarchy narrowing.
#[derive(Debug, Default)]
pub struct PurposeGate {
    parents: HashMap<String, Vec<String>>,
}

impl PurposeGate {
    pub fn exact() -> Self {
        Self {
            parents: HashMap::new(),
        }
    }

    pub fn with_parents(edges: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut parents: HashMap<String, Vec<String>> = HashMap::new();
        for (child, parent) in edges {
            parents.entry(child).or_default().push(parent);
        }
        Self { parents }
    }

    /// Task-value check: kind must match (confidence is irrelevant here).
    pub fn allows(&self, candidate: &MediaKind, node: &MediaKind) -> bool {
        if candidate == node {
            return true;
        }
        self.allows_str(candidate.as_str(), node.as_str())
    }

    /// String-kind check with hierarchy fallback.
    pub fn allows_str(&self, candidate: &str, node: &str) -> bool {
        let candidate = candidate.trim().to_string();
        let node = node.trim().to_string();
        if candidate == node {
            return true;
        }
        let mut seen = HashSet::new();
        let mut stack = vec![candidate];
        while let Some(current) = stack.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if let Some(parents) = self.parents.get(&current) {
                for parent in parents {
                    if parent == &node {
                        return true;
                    }
                    stack.push(parent.clone());
                }
            }
        }
        false
    }

    /// Keep only indices whose kind the gate allows (order-preserving).
    pub fn retain_matching(
        &self,
        indices: &[usize],
        kinds: &[MediaKind],
        node: &MediaKind,
    ) -> Vec<usize> {
        indices
            .iter()
            .copied()
            .filter(|index| {
                kinds
                    .get(*index)
                    .is_some_and(|kind| self.allows(kind, node))
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "../tests/purpose_gate.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/purpose_calibration.rs"]
mod calibration_tests;
