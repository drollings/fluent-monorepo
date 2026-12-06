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

fn assert_same_result(
    a: &Result<ExecutionPlan, ResolverError>,
    b: &Result<ExecutionPlan, ResolverError>,
) {
    match (a, b) {
        (Ok(a), Ok(b)) => {
            assert_eq!(a.order, b.order);
            assert_eq!(a.target_names, b.target_names);
        }
        (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string()),
        (a, b) => panic!("parity mismatch: legacy={a:?} typed={b:?}"),
    }
}

#[test]
fn all_parity_empty_seeds() {
    let reg = build_graph();
    let legacy = DependencyResolver::new(&reg);
    let typed = ResolverAll::new(&reg);
    assert_same_result(&legacy.resolve(&[]), &typed.resolve(&[]));
    let versions = std::collections::HashMap::new();
    assert_same_result(
        &legacy.resolve_versioned(&[], &versions),
        &typed.resolve_versioned(&[], &versions),
    );
}

#[test]
fn all_parity_missing_deps_and_unknown_seeds() {
    let reg = build_graph();
    for strict in [true, false] {
        let legacy = DependencyResolver::new(&reg).with_strict(strict);
        let typed = ResolverAll::new(&reg).with_strict(strict);
        assert_same_result(
            &legacy.resolve(&["does-not-exist"]),
            &typed.resolve(&["does-not-exist"]),
        );
        let versions = std::collections::HashMap::new();
        assert_same_result(
            &legacy.resolve_versioned(&["does-not-exist"], &versions),
            &typed.resolve_versioned(&["does-not-exist"], &versions),
        );
    }
}

#[test]
fn narrow_parity_empty_missing_and_versioned() {
    use bitvec::vec::BitVec;
    let reg = build_graph();
    let caps = CapabilityInterner::new();
    let legacy = DependencyResolver::with_narrowing(&reg, &caps);
    let typed = ResolverNarrow::new(&reg, &caps);
    assert_same_result(&legacy.resolve(&[]), &typed.resolve(&[]));
    assert_same_result(
        &legacy.resolve(&["does-not-exist"]),
        &typed.resolve(&["does-not-exist"]),
    );
    let versions: std::collections::HashMap<String, crate::version::Version> =
        std::collections::HashMap::new();
    assert_same_result(
        &legacy.resolve_versioned(&["build"], &versions),
        &typed.resolve_versioned(&["build"], &versions),
    );
    assert_same_result(
        &legacy.resolve_versioned(&["does-not-exist"], &versions),
        &typed.resolve_versioned(&["does-not-exist"], &versions),
    );
    // Missing provider surfaces identically through both spellings.
    let mut missing_reg = TargetRegistry::new();
    let dep: BitVec = caps.to_bitvec(&["missing-cap"]);
    missing_reg
        .register(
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
    let legacy = DependencyResolver::with_narrowing(&missing_reg, &caps);
    let typed = ResolverNarrow::new(&missing_reg, &caps);
    assert_same_result(
        &legacy.resolve(&["consumer"]),
        &typed.resolve(&["consumer"]),
    );
}

#[test]
fn narrow_parity_transitive_abstract_contest() {
    use crate::target::{Target, TargetRegistry};
    use fluent_types::{ExecutorKind, TargetType};
    use internment::ArcIntern;
    let caps = CapabilityInterner::new();
    let mut reg = TargetRegistry::new();
    let empty = bitvec::vec::BitVec::new();
    let mk = |id: i64, name: &str, ttype: TargetType, depends: &[&str], provides: &[&str]| {
        let d = if depends.is_empty() {
            empty.clone()
        } else {
            caps.to_bitvec(depends)
        };
        let p = if provides.is_empty() {
            empty.clone()
        } else {
            caps.to_bitvec(provides)
        };
        Target::new()
            .id(id)
            .name(ArcIntern::from(name))
            .target_type(ttype)
            .executor(ExecutorKind::Native)
            .depends(d)
            .provides(p)
            .build()
    };
    // Concrete root depends on an abstract node whose self-named capability
    // has two competing providers; narrowing must pick deterministically.
    reg.register(mk(0, "app", TargetType::File, &["mid"], &[]))
        .unwrap();
    reg.register(mk(1, "mid", TargetType::File, &["codec"], &["mid"]))
        .unwrap();
    reg.register(mk(2, "codec", TargetType::Abstract, &[], &[]))
        .unwrap();
    reg.register(mk(3, "codec-a", TargetType::File, &[], &["codec"]))
        .unwrap();
    reg.register(mk(4, "codec-b", TargetType::File, &[], &["codec"]))
        .unwrap();
    let legacy = DependencyResolver::with_narrowing(&reg, &caps);
    let typed = ResolverNarrow::new(&reg, &caps);
    assert_same_result(&legacy.resolve(&["app"]), &typed.resolve(&["app"]));
    let versions = std::collections::HashMap::new();
    assert_same_result(
        &legacy.resolve_versioned(&["app"], &versions),
        &typed.resolve_versioned(&["app"], &versions),
    );
}

#[test]
fn manifest_has_no_async_control_plane_deps() {
    let manifest = include_str!("../Cargo.toml");
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        assert!(
            !trimmed.starts_with("fluent-wvr"),
            "production manifest must not depend on fluent-wvr: {line}"
        );
        assert!(
            !trimmed.starts_with("fluent-wvr-testutil"),
            "manifest must not depend on fluent-wvr-testutil: {line}"
        );
        assert!(
            !trimmed.starts_with("tokio"),
            "production manifest must not depend on tokio: {line}"
        );
    }
}
