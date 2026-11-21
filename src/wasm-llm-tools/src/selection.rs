//! Decision-descent tool selection over a recall shortlist.
//!
//! Selection is two independent procedures that must concur: a gated
//! descent (`descend_tree` over domain → tool levels) picks a winner, and
//! an independent rerank (`rerank_items` over the shortlist) confirms it.
//! Agreement is the task-value signal [T]; a single Choice call's mass,
//! the `FlowAsk.act` gates, and rerank scores are producer self-doubt [C]
//! — they may short-circuit spend but never certify a tool on their own.
//! Anything less than agreement yields `None`, and the caller falls back
//! to recall order (the same fail-open contract as `rerank_items`).

use fluent_llm::client::LlmClient;
use fluent_llm::decision::{
    descend_tree, match_text_label, rerank_items, DescentOutcome, FlowAsk, RerankItem, TreeLevel,
    MAX_DECISION_OPTIONS,
};
use fluent_types::ToolDescriptor;

/// A settled selection: the winning descriptor plus the full descent path
/// for audit. Returned only on agreement between descent and rerank;
/// anything else is `None` (fall back to recall order).
#[derive(Debug, Clone)]
pub struct ToolSelection {
    pub descriptor: ToolDescriptor,
    pub path: Vec<(usize, String)>,
    pub settled: bool,
}

/// Selection policy: act gates plus shortlist cap. Owns no model, no
/// store — it only orchestrates the shared decision procedures.
pub struct SelectionPolicy {
    pub ask: FlowAsk,
    pub max_candidates: usize,
}

impl SelectionPolicy {
    pub fn new(ask: FlowAsk) -> Self {
        Self {
            ask,
            max_candidates: MAX_DECISION_OPTIONS,
        }
    }

    /// Select a tool for `query` from recall-ordered `candidates`.
    /// Returns `None` whenever the procedures disagree, the gates do not
    /// clear, the transport fails, or the candidate set is unusable —
    /// the caller must then use recall order unchanged.
    pub async fn select(
        &self,
        client: &LlmClient,
        query: &str,
        candidates: &[ToolDescriptor],
    ) -> Option<ToolSelection> {
        if candidates.is_empty() {
            return None;
        }
        if candidates.len() == 1 {
            // No decision to make: selecting the only tool spends nothing.
            return Some(ToolSelection {
                descriptor: candidates[0].clone(),
                path: Vec::new(),
                settled: true,
            });
        }
        // Closed-option questions cap at MAX_DECISION_OPTIONS; trim the
        // recall tail (recall order is relevance order, so the tail is the
        // least likely to win anyway).
        let cap = self.max_candidates.clamp(2, MAX_DECISION_OPTIONS);
        let shortlist: Vec<&ToolDescriptor> = candidates.iter().take(cap).collect();

        // Level 0 (domain): distinct primary tags. Skipped when there is
        // nothing to choose between.
        let mut domains: Vec<String> = Vec::new();
        for candidate in &shortlist {
            let domain = candidate
                .tags
                .first()
                .cloned()
                .unwrap_or_else(|| "general".to_string());
            if !domains.contains(&domain) {
                domains.push(domain);
            }
        }
        let mut path: Vec<(usize, String)> = Vec::new();
        let mut survivors: Vec<&ToolDescriptor> = shortlist;
        if usable_options(&domains) {
            let level = TreeLevel {
                state: query.to_string(),
                question: "Which capability domain fits the request?".to_string(),
                options: domains.clone(),
                act: self.ask.act,
            };
            let outcome: DescentOutcome = descend_tree(client, &self.ask, &[level]).await;
            let winner = settled_winner(&outcome)?;
            path.extend(outcome.path);
            // Match leniently against the offered domains: the winner must
            // name something we actually offered, or this is not a decision.
            let domain_refs: Vec<&str> = domains.iter().map(String::as_str).collect();
            let domain = match_text_label(&winner, &domain_refs)?.to_string();
            survivors.retain(|candidate| {
                candidate
                    .tags
                    .first()
                    .map_or(domain == "general", |tag| *tag == domain)
            });
            if survivors.is_empty() {
                return None;
            }
            if survivors.len() == 1 {
                return Some(ToolSelection {
                    descriptor: (*survivors[0]).clone(),
                    path,
                    settled: true,
                });
            }
        }

        // Level 1 (tool): the surviving names, as a closed choice.
        let mut names: Vec<String> = survivors.iter().map(|c| c.name.clone()).collect();
        names.retain(|name| !name.is_empty() && !name.contains(','));
        if names.len() < 2 {
            // Degenerate shortlist (empty or comma-bearing names that would
            // corrupt the option encoding): do not ask, do not guess —
            // the caller falls back to recall order.
            return None;
        }
        let level = TreeLevel {
            state: query.to_string(),
            question: "Which tool should handle the request?".to_string(),
            options: names.clone(),
            act: self.ask.act,
        };
        let outcome: DescentOutcome = descend_tree(client, &self.ask, &[level]).await;
        let winner = settled_winner(&outcome)?;
        path.extend(
            outcome
                .path
                .iter()
                .map(|(level, label)| (level + 1, label.clone())),
        );
        // Match leniently, the way the decision itself was matched: exact
        // labels win, case/quoting variants resolve to the same tool.
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let matched = match_text_label(&winner, &name_refs)?;
        let winner_index = names.iter().position(|name| name == matched)?;

        // Independent confirmation: rerank the same shortlist and require
        // agreement with the descended winner.
        let items: Vec<RerankItem> = survivors
            .iter()
            .enumerate()
            .map(|(index, candidate)| RerankItem {
                id: index.to_string(),
                text: format!("{}: {}", candidate.name, candidate.description),
            })
            .collect();
        let order = rerank_items(client, query, &items, &self.ask).await;
        let confirmed = order.first().copied() == Some(winner_index);
        if !confirmed {
            return None;
        }
        survivors.get(winner_index).map(|candidate| ToolSelection {
            descriptor: (*candidate).clone(),
            path,
            settled: true,
        })
    }
}

/// Options form a question only as a closed set of two or more labels.
fn usable_options(options: &[String]) -> bool {
    options.len() >= 2
        && options.len() <= MAX_DECISION_OPTIONS
        && options.iter().all(|o| !o.is_empty() && !o.contains(','))
}

/// The settled winner's label, or `None` for undecided/failed descents.
fn settled_winner(outcome: &DescentOutcome) -> Option<String> {
    if !outcome.settled {
        return None;
    }
    outcome.decision.as_ref().map(|decision| {
        decision
            .label
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_string()
    })
}

#[cfg(test)]
#[path = "../tests/selection.rs"]
mod tests;
