//! DAG-directed placement: purpose-gated registry + resolver order.
//!
//! Typed slots build a `TargetRegistry`; `DependencyResolver` with
//! `NarrowOne` owns order via `kahn_sort`. Untyped prose keeps its
//! existing path (this module is additive; `route_hierarchical`
//! keeps byte-identical behavior for kind-less calls).

use common_core::interner::CapabilityInterner;
use fluent_dag::error::ResolverError;
use fluent_dag::resolver::{DependencyResolver, ExecutionPlan, ProviderSelection};
use fluent_dag::target::{ExecutorKind, Target, TargetRegistry, TargetType};

use crate::purpose::{MediaKind, PurposeGate};
use fluent_wvr::ArcIntern;

/// One typed slot needing a capability.
#[derive(Debug, Clone)]
pub struct PlaceNeed {
    pub slot: String,
    pub capability: String,
    pub kind: MediaKind,
}

/// One typed provider candidate.
#[derive(Debug, Clone)]
pub struct PlaceCandidate {
    pub name: String,
    pub capability: String,
    pub kind: MediaKind,
    pub essential: bool,
    pub depends: Vec<String>,
}

fn to_bits(interner: &CapabilityInterner, names: &[String]) -> bitvec::vec::BitVec {
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    interner.to_bitvec(&refs)
}

/// Build a purpose-gated registry (kind-mismatched providers dropped).
pub fn build_registry(
    needs: &[PlaceNeed],
    candidates: &[PlaceCandidate],
    gate: &PurposeGate,
    interner: &CapabilityInterner,
) -> TargetRegistry {
    for need in needs {
        interner.intern(&need.capability);
    }
    for candidate in candidates {
        interner.intern(&candidate.capability);
        for dep in &candidate.depends {
            interner.intern(dep);
        }
    }
    let mut registry = TargetRegistry::new();
    let mut id: i64 = 0;
    let mut push = |registry: &mut TargetRegistry, target: Target| {
        let _ = registry.register(target);
        id += 1;
        let _ = id;
    };
    let mut next_id: i64 = 0;
    for need in needs {
        let target = Target::new()
            .id(next_id)
            .name(ArcIntern::from(need.slot.as_str()))
            .target_type(TargetType::Phony)
            .executor(ExecutorKind::Native)
            .depends(to_bits(interner, std::slice::from_ref(&need.capability)))
            .provides(to_bits(interner, &[]))
            .build();
        push(&mut registry, target);
        next_id += 1;
    }
    for candidate in candidates {
        let dominated = !needs.iter().any(|need| {
            need.capability == candidate.capability && gate.allows(&candidate.kind, &need.kind)
        });
        if dominated {
            continue;
        }
        let target = Target::new()
            .id(next_id)
            .name(ArcIntern::from(candidate.name.as_str()))
            .target_type(TargetType::Phony)
            .executor(ExecutorKind::Native)
            .depends(to_bits(interner, &candidate.depends))
            .provides(to_bits(
                interner,
                std::slice::from_ref(&candidate.capability),
            ))
            .essential(candidate.essential)
            .build();
        push(&mut registry, target);
        next_id += 1;
    }
    registry
}

/// Resolve seeds through the gated registry (narrowing losers stay out).
pub fn plan_matching(
    needs: &[PlaceNeed],
    candidates: &[PlaceCandidate],
    gate: &PurposeGate,
    seeds: &[&str],
) -> Result<ExecutionPlan, ResolverError> {
    let interner = CapabilityInterner::new();
    let registry = build_registry(needs, candidates, gate, &interner);
    let resolver = DependencyResolver::with_narrowing(&registry, &interner)
        .with_selection(ProviderSelection::NarrowOne);
    resolver.resolve(seeds)
}

#[cfg(test)]
#[path = "../tests/dag_match.rs"]
mod tests;
