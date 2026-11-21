//! Type-state proving ground: `ResolverAll` needs no interner, `ResolverNarrow`
//! needs one, and both agree with the deprecated alias.

use super::*;
use crate::target::{Target, TargetRegistry};
use crate::tests::common::make_registry;
use fluent_types::{ExecutorKind, TargetType};
use internment::ArcIntern;

fn build_graph() -> TargetRegistry {
    make_registry(crate::tests::common::linear_chain())
}

#[test]
fn all_resolves_without_interner_in_scope() {
    let reg = build_graph();
    // Compile proof: no caps argument exists on this type.
    let resolver = ResolverAll::new(&reg);
    let plan = resolver.resolve(&["build"]).expect("resolves");
    assert_eq!(plan.order, vec![0, 1, 2]);
    // Composition helper skips no entries on a fresh registry.
    assert_eq!(plan.resolve_names(&reg), plan.target_names);
}

#[test]
fn narrow_refuses_unknown_capabilities_as_typed_errors() {
    use bitvec::vec::BitVec;
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    let dep: BitVec = caps.to_bitvec(&["missing-cap"]);
    reg.register(
        Target::new()
            .id(0)
            .name(ArcIntern::from("consumer"))
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(dep)
            .provides(BitVec::new())
            .build(),
    )
    .unwrap();
    let resolver = ResolverNarrow::new(&reg, &caps);
    let err = resolver.resolve(&["consumer"]).unwrap_err();
    assert!(
        matches!(err, ResolverError::MissingDependency(_)),
        "typed missing-provider error, got {err:?}"
    );
}

#[test]
fn alias_and_new_types_agree_on_build_graph() {
    let reg = build_graph();
    let legacy = DependencyResolver::new(&reg);
    let legacy_plan = legacy.resolve(&["build"]).expect("legacy");
    let typed = ResolverAll::new(&reg);
    let typed_plan = typed.resolve(&["build"]).expect("typed");
    assert_eq!(legacy_plan.order, typed_plan.order);
    assert_eq!(legacy_plan.target_names, typed_plan.target_names);
}

#[test]
fn narrow_alias_and_typed_agree_on_versioned_seeds() {
    use std::collections::HashMap;
    let reg = build_graph();
    let caps = CapabilityInterner::new();
    let versions: HashMap<String, crate::version::Version> = HashMap::new();
    let legacy = DependencyResolver::with_narrowing(&reg, &caps);
    let typed = ResolverNarrow::new(&reg, &caps);
    let a = legacy
        .resolve_versioned(&["build"], &versions)
        .expect("legacy versioned");
    let b = typed
        .resolve_versioned(&["build"], &versions)
        .expect("typed versioned");
    assert_eq!(a.order, b.order);
}

#[test]
fn resolve_names_skips_stale_indices() {
    let reg = build_graph();
    let plan = ExecutionPlan {
        order: vec![0, 1, 2, 999],
        target_names: vec![],
    };
    let names = plan.resolve_names(&reg);
    assert_eq!(names.len(), 3);
    let targets = plan.targets(&reg);
    assert_eq!(targets.len(), 3);
}
