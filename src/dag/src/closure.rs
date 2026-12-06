use std::collections::HashSet;

use crate::error::ResolverError;
use common_core::interner::CapabilityInterner;

use crate::narrowing;
use crate::target::TargetRegistry;

pub(crate) struct ClosureCtx<'a> {
    pub registry: &'a TargetRegistry,
    pub caps: Option<&'a CapabilityInterner>,
    pub strict: bool,
}

/// Capability-scoped rejection: version pins exclude a target globally,
/// while narrowing losers are excluded only for the capability they lost.
/// A target that loses capability `C1` stays eligible as the provider of
/// an uncontested `C2`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RejectionFilter<'a> {
    pub excluded_targets: Option<&'a HashSet<usize>>,
    pub rejected_bindings: Option<&'a HashSet<(usize, usize)>>,
}

impl RejectionFilter<'_> {
    pub fn none() -> Self {
        Self {
            excluded_targets: None,
            rejected_bindings: None,
        }
    }

    fn is_skipped(&self, cap_idx: usize, provider_bit: usize) -> bool {
        self.excluded_targets
            .is_some_and(|excluded| excluded.contains(&provider_bit))
            || self
                .rejected_bindings
                .is_some_and(|bindings| bindings.contains(&(cap_idx, provider_bit)))
    }
}

/// The shared implicit-name fallback: a capability with no registered
/// providers resolves to the target whose name matches the capability name
/// (NarrowOne only — callers pass `caps` through only in that mode).
/// Returns the provider's bit index, or `None` when there is no name match.
/// Pure lookup — rejection/visited guards and strict-error policy stay with
/// the callers (`transitive_closure` below and the resolver's narrowing
/// loop), whose control flow differs.
pub(crate) fn implicit_provider_bit(
    registry: &TargetRegistry,
    caps: Option<&CapabilityInterner>,
    cap_idx: usize,
) -> Option<usize> {
    let caps = caps?;
    let cap_name = caps.get_name(cap_idx)?;
    registry.get(&cap_name).map(|t| t.id as usize)
}

/// DFS over `depends` edges pushing all non-rejected, non-visited providers.
///
/// For each required capability:
///   - skip if `satisfied` contains it (NarrowOne durability guard);
///   - skip providers the filter rejects for that capability (version pins
///     globally, narrowing losers only for the capability they lost);
///   - 0 providers → implicit name fallback (NarrowOne only: a target whose
///     name matches the capability name), else strict-error or skip;
///   - N providers → push all non-rejected, non-visited providers.
pub(crate) fn transitive_closure(
    ctx: &ClosureCtx,
    seeds: impl IntoIterator<Item = usize>,
    satisfied: Option<&HashSet<usize>>,
    filter: &RejectionFilter,
) -> Result<HashSet<usize>, ResolverError> {
    let mut visited: HashSet<usize> = HashSet::new();
    let mut stack: Vec<usize> = seeds.into_iter().collect();

    while let Some(bit_idx) = stack.pop() {
        if visited.contains(&bit_idx) {
            continue;
        }
        let target =
            ctx.registry
                .get_by_bit_index(bit_idx)
                .ok_or(ResolverError::TargetNotFound(format!(
                    "bit_index {bit_idx}"
                )))?;

        visited.insert(bit_idx);

        for cap_idx in target.depends.iter_ones() {
            if satisfied.is_some_and(|sat| sat.contains(&cap_idx)) {
                continue;
            }

            let providers = ctx.registry.get_providers(cap_idx);

            if providers.is_empty() {
                if let Some(p_bit) = implicit_provider_bit(ctx.registry, ctx.caps, cap_idx) {
                    if !visited.contains(&p_bit) && !filter.is_skipped(cap_idx, p_bit) {
                        stack.push(p_bit);
                    }
                    continue;
                }
                if ctx.strict {
                    return Err(narrowing::missing_provider_error(
                        ctx.caps,
                        cap_idx,
                        &target.name,
                    ));
                }
                continue;
            }

            for provider in &providers {
                let p_bit = provider.id as usize;
                if !visited.contains(&p_bit) && !filter.is_skipped(cap_idx, p_bit) {
                    stack.push(p_bit);
                }
            }
        }
    }

    Ok(visited)
}

#[cfg(test)]
#[path = "../tests/closure.rs"]
mod tests;
