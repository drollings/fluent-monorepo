use crate::tokens::{estimate_tokens, TokenBudget};
use crate::ChatMessage;

/// Token-budget context packing. Canonical owner of token-budget logic in the
/// workspace: prompt packing, LOD selection, and first-fit-decreasing
/// bin-packing all live here so every consumer shares one `ContextPacker`.
///
/// Coral (`coral-context`) delegates its graph packing to this type via the
/// shared `ffd_pack` budget-fit core; Node-specific helpers stay coral-side.
pub struct ContextPacker {
    budget: TokenBudget,
}

/// LOD distance cutoffs (graph-distance units): index is the LOD level.
// Tuned thresholds, not derived constants — change only with golden updates.
const LOD_CUTOFFS: [f64; 5] = [1.0, 2.0, 3.0, 4.0, 5.0];

impl ContextPacker {
    pub fn new(max_tokens: u64) -> Self {
        Self {
            budget: TokenBudget(max_tokens),
        }
    }

    pub fn max_tokens(&self) -> u64 {
        self.budget.0
    }

    /// Estimate token count from text length (Unicode-script-aware).
    pub fn estimate_tokens(text: &str) -> u64 {
        estimate_tokens(text)
    }

    /// Select the appropriate LOD level based on graph distance.
    /// Closer nodes get more detailed LOD (lower index).
    /// System and query bypass the budget (only context truncates).
    pub fn select_lod_by_distance(graph_distance: f64, avg_degree: f64) -> u8 {
        let effective_distance = graph_distance / (1.0 + avg_degree / (avg_degree + 1.0));
        for (level, cutoff) in LOD_CUTOFFS.iter().enumerate() {
            if effective_distance < *cutoff {
                return level as u8;
            }
        }
        LOD_CUTOFFS.len() as u8
    }

    pub fn pack_context(
        &self,
        system_prompt: &str,
        context: &str,
        query: &str,
    ) -> Vec<ChatMessage> {
        let truncated_context = self.budget.truncate_to_budget(context);
        vec![
            ChatMessage {
                role: "system".into(),
                content: system_prompt.to_string(),
            },
            ChatMessage {
                role: "user".into(),
                content: format!("Context:\n{truncated_context}\n\nQuery: {query}"),
            },
        ]
    }

    /// First-Fit Decreasing bin-pack of `(text, payload)` items into the token
    /// budget, sorted by decreasing estimated token cost. Returns the payloads
    /// whose texts fit within the budget.
    ///
    /// This is the shared budget-fit core; coral's graph packing delegates to
    /// it (see `coral_context::packer`).
    pub fn ffd_pack<'a, T: ?Sized>(&self, items: &[(&'a str, &'a T)]) -> Vec<&'a T> {
        let mut sorted: Vec<(u64, &'a T)> = items
            .iter()
            .map(|(text, payload)| (Self::estimate_tokens(text), *payload))
            .collect();
        sorted.sort_by_key(|(tokens, _)| std::cmp::Reverse(*tokens));

        let mut used_tokens = 0u64;
        let mut packed = Vec::new();
        for (tokens, payload) in sorted {
            if used_tokens + tokens <= self.budget.0 {
                packed.push(payload);
                used_tokens += tokens;
            }
        }
        packed
    }
}

#[cfg(test)]
#[path = "../tests/context_packer.rs"]
mod tests;
