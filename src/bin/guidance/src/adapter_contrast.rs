//! Cross-language contrast (parallel explain): juxtaposition-only
//! rendering over the shared resolver and vocabulary.
//!
//! Battery-served: the bilingual battery drives `explain_contrast`
//! until the MCP/CLI contrast tool wires it next. Juxtaposition
//! only, never synthesis.

use super::GuidanceNode;
use fluent_mcp::source::KnowledgeSource;
use fluent_mcp::taxonomy::NodeId;
use guidance_core::query::resolve::resolve_counterpart;
use guidance_core::search_types::{CodeSymbolType, EntityMetadata, FragmentContent, SearchHit};

impl GuidanceNode {
    /// Override the descriptor languages (default `rust`): the C++
    /// node registers `cpp` so agents always tell sources apart.
    /// Builder-style; validation already happened at `bound`.
    #[must_use]
    pub fn with_languages(mut self, languages: Vec<String>) -> Self {
        self.descriptor = self.descriptor.clone().with_languages(languages);
        self
    }
}

/// Every distinct `(name, kind, scope)` code symbol named by these
/// hits, in first-seen order. Entity metadata and evidence metadata
/// both speak; a symbol named twice is listed once.
#[must_use]
pub fn contrast_symbols_of(hits: &[SearchHit]) -> Vec<(String, CodeSymbolType, String)> {
    let mut out: Vec<(String, CodeSymbolType, String)> = Vec::new();
    let mut push_metadata = |metadata: &Option<EntityMetadata>| {
        if let Some(EntityMetadata::Code {
            symbol_name: Some(name),
            scope,
            symbol_type,
            ..
        }) = metadata
        {
            let scope = scope.clone().unwrap_or_default();
            if !out.iter().any(|(known_name, known_kind, known_scope)| {
                known_name == name && known_kind == symbol_type && known_scope == &scope
            }) {
                out.push((name.clone(), *symbol_type, scope));
            }
        }
    };
    for hit in hits {
        push_metadata(&hit.entity.metadata);
        for evidence in &hit.evidence {
            push_metadata(&evidence.metadata);
        }
    }
    out
}

/// Display title for one hit. Same rule as the MCP shell's title
/// (first declared code name in evidence, else the entity id): one
/// title rule, two renderers.
fn contrast_label(hit: &SearchHit) -> String {
    for evidence in &hit.evidence {
        if let Some(EntityMetadata::Code {
            symbol_name: Some(name),
            ..
        }) = &evidence.metadata
        {
            return name.clone();
        }
    }
    hit.entity.id.clone()
}

/// First text payload of one hit: the first non-empty evidence text,
/// else the entity text, else the label. Tiers stay single-full —
/// the shared LOD rule picks the fallback, never a second copy.
fn contrast_body(hit: &SearchHit) -> String {
    for evidence in &hit.evidence {
        if let FragmentContent::Text { text } = &evidence.content {
            if !text.trim().is_empty() {
                return text.clone();
            }
        }
    }
    if let FragmentContent::Text { text } = &hit.entity.content {
        if !text.trim().is_empty() {
            return text.clone();
        }
    }
    contrast_label(hit)
}

/// One contrast row per hit (up to `limit`), provenance-tagged at
/// the serving node so agents always tell sources apart.
#[must_use]
pub fn contrast_rows_for(
    hits: &[SearchHit],
    node: &NodeId,
    limit: usize,
) -> Vec<fluent_knowledge::contrast::ContrastRow> {
    hits
        .iter()
        .take(limit)
        .map(|hit| {
            fluent_knowledge::contrast::ContrastRow::new(
                &contrast_label(hit),
                &contrast_body(hit),
                &format!("[{}] {}", node.0, hit.file.relative_path),
            )
        })
        .collect()
}

/// Parallel explain on two nodes: recall each side independently,
/// pair established counterparts through canonical keys, render both
/// sides juxtaposed with provenance. An empty side renders an
/// explicit abstention marker, never silence; the mapping block lists
/// only established key equalities, never comparison prose.
pub fn explain_contrast(
    query: &str,
    left: &GuidanceNode,
    right: &GuidanceNode,
    limit: usize,
) -> Result<String, String> {
    let recall = |node: &GuidanceNode| match node.recall_fused(query, limit) {
        Ok(hits) => Ok(hits),
        Err(error) if error.is_empty() => Ok(Vec::new()),
        Err(error) => Err(error.to_string()),
    };
    let left_hits = recall(left)?;
    let right_hits = recall(right)?;
    let left_rows = contrast_rows_for(&left_hits, left.node_id(), limit);
    let right_rows = contrast_rows_for(&right_hits, right.node_id(), limit);
    // Pairing composes the one resolver over one vocabulary
    // builder: each distinct left symbol (with its persisted calls)
    // resolved against the right vocabulary (fuzzy arm authorized —
    // the battery gates it), first spelling wins per key, output
    // sorted by key so repeats are byte-identical. Scope strings
    // ride the listing for display; the resolver never compares them.
    let right_vocab = right.contrast_vocab(&right_hits);
    let listed = contrast_symbols_of(&left_hits);
    let left_vocab = left.contrast_vocab(&left_hits);
    debug_assert_eq!(listed.len(), left_vocab.len());
    let mut mappings: Vec<(String, String, String)> = Vec::new();
    for ((name, _kind, scope), query_symbol) in listed.into_iter().zip(left_vocab) {
        if let Some(hit) = resolve_counterpart(&query_symbol, &right_vocab, true) {
            let display = if scope.is_empty() {
                name
            } else {
                format!("{scope}::{name}")
            };
            if !mappings.iter().any(|(key, _, _)| key == &hit.key) {
                mappings.push((hit.key, display, hit.name));
            }
        }
    }
    mappings.sort();
    let mut out = String::new();
    if mappings.is_empty() {
        out.push_str("## Mappings: none established — juxtaposition only.\n");
    } else {
        out.push_str("## Mappings (canonical → left ↔ right)\n");
        for (key, left_display, right_name) in &mappings {
            out.push_str(&format!("- `{key}`: {left_display} ↔ {right_name}\n"));
        }
    }
    out.push_str(&fluent_knowledge::contrast::render_contrast(
        query,
        &left.node_id().0,
        &left_rows,
        &right.node_id().0,
        &right_rows,
        0,
    ));
    Ok(out)
}
