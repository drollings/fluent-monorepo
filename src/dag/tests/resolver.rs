use super::*;
use crate::target::{Target, TargetRegistry};
use crate::tests::common::{make_bitset, make_registry};
use bitvec::vec::BitVec;
use fluent_types::{ExecutorKind, TargetType};
use internment::ArcIntern;
use std::time::Instant;

type Entry<'a> = (i64, &'a str, TargetType, &'a [&'a str], &'a [&'a str], bool);

fn register_targets(reg: &mut TargetRegistry, caps: &CapabilityInterner, entries: &[Entry<'_>]) {
    for &(id, name, ttype, depends, provides, essential) in entries {
        let d: BitVec = if depends.is_empty() {
            BitVec::new()
        } else {
            caps.to_bitvec(depends)
        };
        let p: BitVec = if provides.is_empty() {
            BitVec::new()
        } else {
            caps.to_bitvec(provides)
        };
        reg.register(
            Target::new()
                .id(id)
                .name(name.into())
                .target_type(ttype)
                .executor(ExecutorKind::Native)
                .depends(d)
                .provides(p)
                .essential(essential)
                .build(),
        )
        .unwrap();
    }
}

#[test]
fn test_linear_chain() {
    let targets = crate::tests::common::linear_chain();
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let plan = resolver.resolve(&["build"]).expect("resolve");
    assert_eq!(plan.order, vec![0, 1, 2]);
}

#[test]
fn test_diamond_graph() {
    let targets = crate::tests::common::diamond();
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let plan = resolver.resolve(&["top"]).expect("resolve");
    assert_eq!(plan.order.len(), 4);
    assert_eq!(plan.order[0], 0);
    assert_eq!(plan.order[3], 3);
}

#[test]
fn test_missing_dependency_strict() {
    let targets = vec![
        Target::new()
            .id(0)
            .name("orphan".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[0, 1]))
            .provides(make_bitset(&[2]))
            .build(),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg).with_strict(true);
    assert!(resolver.resolve(&["orphan"]).is_err());
}

#[test]
fn test_circular_dependency() {
    let targets = vec![
        Target::new()
            .id(0)
            .name("a".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[1]))
            .provides(make_bitset(&[0]))
            .build(),
        Target::new()
            .id(1)
            .name("b".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[0]))
            .provides(make_bitset(&[1]))
            .build(),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    assert!(matches!(
        resolver.resolve(&["a"]),
        Err(ResolverError::CircularDependency)
    ));
}

#[test]
fn test_narrow_one_empty_input() {
    let reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    let resolver = DependencyResolver::with_narrowing(&reg, &caps);
    let plan = resolver.resolve(&[]).expect("empty input");
    assert!(plan.is_empty(), "expected empty");
}

#[test]
fn test_narrow_one_strict_missing_provider() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[(
            0,
            "consumer",
            TargetType::File,
            &["nonexistent"],
            &[],
            false,
        )],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(true);
    let err = resolver.resolve(&["consumer"]).unwrap_err();
    assert!(matches!(err, ResolverError::MissingDependency(_)));
}

#[test]
fn test_narrow_one_disambiguate_single_animal_provider() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    for (i, (name, provides, deps)) in [
        ("bee", vec!["insect", "color_vision"], vec![]),
        ("insect", vec!["animal"], vec![]),
        ("jellyfish", vec!["animal"], vec![]),
        ("consumer", vec![], vec!["animal"]),
    ]
    .iter()
    .enumerate()
    {
        let deps_bits: BitVec = if deps.is_empty() {
            BitVec::new()
        } else {
            caps.to_bitvec(deps)
        };
        let provides_bits: BitVec = if provides.is_empty() {
            BitVec::new()
        } else {
            caps.to_bitvec(provides)
        };
        reg.register(
            Target::new()
                .id(i as i64)
                .name((*name).into())
                .target_type(if provides.is_empty() {
                    TargetType::File
                } else {
                    TargetType::Abstract
                })
                .executor(ExecutorKind::Native)
                .depends(deps_bits)
                .provides(provides_bits)
                .build(),
        )
        .unwrap();
    }
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let result = resolver.resolve(&["consumer"]);
    match result {
        Err(ResolverError::AmbiguousDependency { name, candidates }) => {
            assert_eq!(name, "animal");
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected AmbiguousDependency, got: {other:?}"),
    }
}

#[test]
fn test_narrow_one_disambiguate_with_locality_preference() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();

    let entries: &[Entry<'_>] = &[
        (
            0,
            "bee",
            TargetType::File,
            &[],
            &["insect", "color_vision"],
            false,
        ),
        (1, "stoat", TargetType::File, &[], &["mammal"], false),
        (
            2,
            "insect",
            TargetType::Abstract,
            &[],
            &["animal", "cognitive"],
            false,
        ),
        (
            3,
            "mammal",
            TargetType::Abstract,
            &[],
            &["animal", "cognitive"],
            false,
        ),
        (
            4,
            "color_vision",
            TargetType::Abstract,
            &[],
            &["vision"],
            false,
        ),
        (
            5,
            "confuse_bee",
            TargetType::File,
            &["insect", "color_vision"],
            &["confuse", "agency"],
            false,
        ),
        (
            6,
            "stun_stoat",
            TargetType::File,
            &["mammal"],
            &["confuse", "agency"],
            false,
        ),
        (7, "confuse", TargetType::Abstract, &[], &[], true),
        (8, "animal", TargetType::Abstract, &[], &[], true),
        (9, "cognitive", TargetType::Abstract, &[], &[], false),
        (10, "vision", TargetType::Abstract, &[], &[], false),
    ];

    register_targets(&mut reg, &caps, entries);

    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);

    let plan_bee = resolver.resolve(&["confuse", "bee"]).expect("confuse bee");
    assert!(plan_bee.target_names.contains(&"bee".to_string()));
    assert!(
        plan_bee.target_names.contains(&"confuse_bee".to_string()),
        "should select confuse_bee over stun_stoat for bee input: {:?}",
        plan_bee.target_names
    );
    assert!(
        !plan_bee.target_names.contains(&"stun_stoat".to_string()),
        "stun_stoat should not be selected for bee input"
    );

    let plan_stoat = resolver
        .resolve(&["confuse", "stoat"])
        .expect("confuse stoat");
    assert!(plan_stoat.target_names.contains(&"stoat".to_string()));
    assert!(
        plan_stoat.target_names.contains(&"stun_stoat".to_string()),
        "should select stun_stoat for stoat input: {:?}",
        plan_stoat.target_names
    );
    assert!(
        !plan_stoat.target_names.contains(&"confuse_bee".to_string()),
        "confuse_bee should not be selected for stoat input"
    );
}

#[test]
fn test_narrow_one_ambiguity_reported_when_multiple_providers() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();

    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "consumer", TargetType::File, &["animal"], &[], false),
            (
                1,
                "provider_a",
                TargetType::Abstract,
                &[],
                &["animal"],
                false,
            ),
            (
                2,
                "provider_b",
                TargetType::Abstract,
                &[],
                &["animal"],
                false,
            ),
        ],
    );

    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let result = resolver.resolve(&["consumer"]);
    match result {
        Err(ResolverError::AmbiguousDependency { name, candidates }) => {
            assert_eq!(name, "animal");
            assert_eq!(candidates.len(), 2);
            assert!(candidates.contains(&"provider_a".to_string()));
            assert!(candidates.contains(&"provider_b".to_string()));
        }
        Ok(plan) => {
            panic!(
                "expected AmbiguousDependency, got Ok with: {:?}",
                plan.target_names
            );
        }
        Err(other) => panic!("expected AmbiguousDependency, got: {other:?}"),
    }
}

#[test]
fn test_narrow_one_loser_not_readded_by_final_expansion() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (
                0,
                "bee",
                TargetType::File,
                &[],
                &["insect", "color_vision"],
                false,
            ),
            (1, "stoat", TargetType::File, &[], &["mammal"], false),
            (
                2,
                "confuse_bee",
                TargetType::File,
                &["insect", "color_vision"],
                &["confuse"],
                false,
            ),
            (
                3,
                "stun_stoat",
                TargetType::File,
                &["mammal"],
                &["confuse"],
                false,
            ),
            (4, "confuse", TargetType::Abstract, &[], &[], true),
            (
                5,
                "rate_confusion",
                TargetType::File,
                &["confuse"],
                &["rated"],
                false,
            ),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let plan = resolver
        .resolve(&["confuse", "bee", "rate_confusion"])
        .expect("resolve");
    assert!(plan.target_names.contains(&"confuse_bee".to_string()));
    assert!(
        !plan.target_names.contains(&"stun_stoat".to_string()),
        "narrowing loser stun_stoat was re-added: {:?}",
        plan.target_names
    );
}

#[test]
fn test_narrow_one_loser_re_enters_via_different_cap() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (
                0,
                "bee",
                TargetType::File,
                &[],
                &["insect", "color_vision"],
                false,
            ),
            (1, "stoat", TargetType::File, &[], &["mammal"], false),
            (
                2,
                "confuse_bee",
                TargetType::File,
                &["insect", "color_vision"],
                &["confuse"],
                false,
            ),
            (
                3,
                "stun_stoat",
                TargetType::File,
                &["mammal"],
                &["confuse", "stun_grenade"],
                false,
            ),
            (4, "confuse", TargetType::Abstract, &[], &[], true),
            (
                5,
                "rate_confusion",
                TargetType::File,
                &["confuse"],
                &["rated"],
                false,
            ),
            (
                6,
                "grenade_user",
                TargetType::File,
                &["stun_grenade"],
                &[],
                false,
            ),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let plan = resolver
        .resolve(&["confuse", "bee", "rate_confusion", "grenade_user"])
        .expect("resolve");
    assert!(plan.target_names.contains(&"confuse_bee".to_string()));
    assert!(
        plan.target_names.contains(&"stun_stoat".to_string()),
        "stun_stoat should re-enter via its uncontested 'stun_grenade' cap: {:?}",
        plan.target_names
    );
}

#[test]
fn test_non_strict_allows_unresolved_deps() {
    let targets = vec![
        Target::new()
            .id(0)
            .name("orphan".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[0, 1]))
            .provides(make_bitset(&[2]))
            .build(),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg).with_strict(false);
    let plan = resolver.resolve(&["orphan"]).expect("non-strict resolve");
    assert_eq!(plan.order, vec![0]);
}

#[test]
fn test_deterministic_order() {
    let mut targets: Vec<Target> = Vec::new();
    for i in 0..50 {
        targets.push(
            Target::new()
                .id(i as i64)
                .name(ArcIntern::from(format!("target_{i:03}")))
                .target_type(TargetType::File)
                .executor(ExecutorKind::Native)
                .depends(BitVec::new())
                .provides(make_bitset(&[i]))
                .build(),
        );
    }
    targets.push(
        Target::new()
            .id(100)
            .name("final".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends({
                let mut bv = BitVec::new();
                bv.resize(50, false);
                for i in 0..50 {
                    bv.set(i, true);
                }
                bv
            })
            .provides(make_bitset(&[100]))
            .build(),
    );
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let plan1 = resolver.resolve(&["final"]).expect("resolve 1");
    let plan2 = resolver.resolve(&["final"]).expect("resolve 2");
    assert_eq!(plan1.order, plan2.order);
    assert_eq!(plan1.target_names, plan2.target_names);
}

#[test]
fn test_deep_chain_resolve() {
    let depth = 200;
    let mut targets: Vec<Target> = Vec::new();
    for i in 0..depth {
        let deps = if i == 0 {
            BitVec::new()
        } else {
            make_bitset(&[i - 1])
        };
        targets.push(
            Target::new()
                .id(i as i64)
                .name(ArcIntern::from(format!("step_{i:04}")))
                .target_type(TargetType::File)
                .executor(ExecutorKind::Native)
                .depends(deps)
                .provides(make_bitset(&[i]))
                .build(),
        );
    }
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let last = format!("step_{:04}", depth - 1);
    let plan = resolver.resolve(&[&last]).expect("deep chain resolve");
    assert_eq!(plan.order.len(), depth);
    for (i, &bit_idx) in plan.order.iter().enumerate() {
        assert_eq!(bit_idx, i);
    }
}

#[test]
fn test_multiple_providers_for_capability() {
    let targets = vec![
        Target::new()
            .id(0)
            .name("consumer".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[2]))
            .provides(BitVec::new())
            .build(),
        Target::new()
            .id(1)
            .name("provider_a".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(BitVec::new())
            .provides(make_bitset(&[2]))
            .build(),
        Target::new()
            .id(2)
            .name("provider_b".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(BitVec::new())
            .provides(make_bitset(&[2]))
            .build(),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let plan = resolver
        .resolve(&["consumer"])
        .expect("multi-provider resolve");
    assert_eq!(plan.order.len(), 3);
    assert!(plan.order.contains(&0));
    assert!(plan.order.contains(&1));
    assert!(plan.order.contains(&2));
    assert!(
        plan.order.iter().position(|&i| i == 1).unwrap()
            < plan.order.iter().position(|&i| i == 0).unwrap()
    );
    assert!(
        plan.order.iter().position(|&i| i == 2).unwrap()
            < plan.order.iter().position(|&i| i == 0).unwrap()
    );
}

#[test]
fn test_self_providing_chain() {
    let targets = vec![
        Target::new()
            .id(0)
            .name("self_provider".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[0]))
            .provides(make_bitset(&[0]))
            .build(),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let plan = resolver
        .resolve(&["self_provider"])
        .expect("self-provide resolve");
    assert_eq!(plan.order, vec![0]);
}

#[test]
fn test_empty_resolve() {
    let reg = TargetRegistry::new();
    let resolver = DependencyResolver::new(&reg);
    let plan = resolver
        .resolve(&[])
        .expect("empty resolve on empty registry");
    assert!(plan.is_empty(), "expected empty");
}

#[test]
fn test_nonexistent_target() {
    let reg = TargetRegistry::new();
    let resolver = DependencyResolver::new(&reg);
    let result = resolver.resolve(&["nonexistent"]);
    assert!(matches!(result, Err(ResolverError::TargetNotFound(_))));
}

#[test]
fn test_breadth_first_fan_out() {
    let fan_out = 100;
    let mut targets: Vec<Target> = Vec::new();
    targets.push(
        Target::new()
            .id(0)
            .name("root".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(BitVec::new())
            .provides(make_bitset(&[0]))
            .build(),
    );
    let mut final_deps = BitVec::new();
    final_deps.resize(fan_out + 1, false);
    for i in 0..fan_out {
        let cap_idx = i + 1;
        final_deps.set(cap_idx, true);
        targets.push(
            Target::new()
                .id(cap_idx as i64)
                .name(ArcIntern::from(format!("leaf_{i:04}")))
                .target_type(TargetType::File)
                .executor(ExecutorKind::Native)
                .depends(make_bitset(&[0]))
                .provides(make_bitset(&[cap_idx]))
                .build(),
        );
    }
    targets.push(
        Target::new()
            .id((fan_out + 1) as i64)
            .name("final".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(final_deps)
            .provides(make_bitset(&[fan_out + 1]))
            .build(),
    );
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let start = Instant::now();
    let plan = resolver.resolve(&["final"]).expect("fan-out resolve");
    let elapsed = start.elapsed();
    assert_eq!(plan.order.len(), fan_out + 2);
    assert_eq!(plan.order[0], 0);
    assert_eq!(*plan.order.last().unwrap(), (fan_out + 1));
    let per_node_us = elapsed.as_micros() as f64 / (fan_out + 2) as f64;
    eprintln!(
        "[perf] breadth_first_fan_out: {fan_out} leaves, {}us total, {per_node_us:.1}us/node",
        elapsed.as_micros()
    );
    assert!(
        elapsed.as_millis() < 200,
        "fan-out perf degraded: {}ms",
        elapsed.as_millis()
    );
}

#[test]
fn test_resolve_perf_large_dag() {
    let n = 300;
    let mut targets: Vec<Target> = Vec::new();
    for i in 0..n {
        let deps: BitVec = if i == 0 {
            BitVec::new()
        } else {
            let parent = i - 1;
            let mut bv = BitVec::new();
            bv.resize(parent + 1, false);
            bv.set(parent, true);
            bv
        };
        targets.push(
            Target::new()
                .id(i as i64)
                .name(ArcIntern::from(format!("t_{i:04}")))
                .target_type(TargetType::File)
                .executor(ExecutorKind::Native)
                .depends(deps)
                .provides(make_bitset(&[i]))
                .build(),
        );
    }
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let start = Instant::now();
    let plan = resolver.resolve(&["t_0299"]).expect("large dag resolve");
    let elapsed = start.elapsed();
    eprintln!(
        "[perf] large_dag ({n} nodes linear): {}us total, {:.1}us/node",
        elapsed.as_micros(),
        elapsed.as_micros() as f64 / n as f64,
    );
    assert_eq!(plan.order.len(), n);
    assert!(
        elapsed.as_millis() < 100,
        "large DAG perf degraded: {}ms",
        elapsed.as_millis()
    );
}

#[test]
fn test_resolve_perf_diamond_deep() {
    let height = 80;
    let mut targets: Vec<Target> = Vec::new();
    for level in 0..height {
        let cap = level;
        let deps: BitVec = if level == 0 {
            BitVec::new()
        } else {
            make_bitset(&[level - 1])
        };
        targets.push(
            Target::new()
                .id((level * 3) as i64)
                .name(ArcIntern::from(format!("l{level:03}_base")))
                .target_type(TargetType::File)
                .executor(ExecutorKind::Native)
                .depends(deps)
                .provides(make_bitset(&[cap]))
                .build(),
        );
        targets.push(
            Target::new()
                .id((level * 3 + 1) as i64)
                .name(ArcIntern::from(format!("l{level:03}_a")))
                .target_type(TargetType::File)
                .executor(ExecutorKind::Native)
                .depends(make_bitset(&[cap]))
                .provides(make_bitset(&[cap + 1]))
                .build(),
        );
        targets.push(
            Target::new()
                .id((level * 3 + 2) as i64)
                .name(ArcIntern::from(format!("l{level:03}_b")))
                .target_type(TargetType::File)
                .executor(ExecutorKind::Native)
                .depends(make_bitset(&[cap, cap + 1]))
                .provides(make_bitset(&[cap + 2]))
                .build(),
        );
    }
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let start = Instant::now();
    let top = format!("l{:03}_b", height - 1);
    let plan = resolver.resolve(&[&top]).expect("deep diamond resolve");
    let elapsed = start.elapsed();
    eprintln!(
        "[perf] deep_diamond (height={height}): {}us total, {} nodes resolved",
        elapsed.as_micros(),
        plan.order.len(),
    );
    assert!(plan.order.len() >= height * 2);
    assert!(
        elapsed.as_millis() < 200,
        "deep diamond perf degraded: {}ms",
        elapsed.as_millis()
    );
}

#[test]
fn test_resolve_strict_missing_dependency_errors() {
    let targets = vec![
        Target::new()
            .id(0)
            .name("consumer".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[99]))
            .provides(BitVec::new())
            .build(),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg).with_strict(true);
    let err = resolver.resolve(&["consumer"]).unwrap_err();
    assert!(matches!(err, ResolverError::MissingDependency(_)));
}

#[test]
fn test_resolve_non_strict_skips_missing() {
    let targets = vec![
        Target::new()
            .id(0)
            .name("consumer".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[99]))
            .provides(BitVec::new())
            .build(),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg).with_strict(false);
    let plan = resolver
        .resolve(&["consumer"])
        .expect("non-strict missing dep");
    assert_eq!(plan.order, vec![0]);
}

#[test]
fn test_resolve_shared_dependency() {
    let targets = vec![
        Target::new()
            .id(0)
            .name("lib".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(BitVec::new())
            .provides(make_bitset(&[0]))
            .build(),
        Target::new()
            .id(1)
            .name("app_a".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[0]))
            .provides(make_bitset(&[1]))
            .build(),
        Target::new()
            .id(2)
            .name("app_b".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[0]))
            .provides(make_bitset(&[2]))
            .build(),
        Target::new()
            .id(3)
            .name("suite".into())
            .target_type(TargetType::File)
            .executor(ExecutorKind::Native)
            .depends(make_bitset(&[1, 2]))
            .provides(BitVec::new())
            .build(),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let plan = resolver.resolve(&["suite"]).expect("shared dep resolve");
    assert_eq!(plan.order[0], 0);
    assert_eq!(plan.order.len(), 4);
}

/// Determinism golden for the resolve→plan path over a 12-target registry
/// exercising every edge-derivation shape at once: a contested capability
/// with two providers (`cap3` is provided by both `alpha` and `delta`), a
/// self-provided dependency bit (`delta` provides and depends on `cap3`/
/// `cap5` — self-edges skipped), and a disjoint component (`juliet`, `kilo`,
/// `lima`) that never enters the plan when seeding elsewhere. The exact
/// joined order is the contract: any change to in-degree seeding, edge
/// derivation, or the shared Kahn core that alters this output is a
/// behavior change.
#[test]
fn test_plan_order_determinism_golden() {
    let targets = vec![
        crate::tests::common::target(0, "alpha", &[], &[0, 3], false),
        crate::tests::common::target(1, "bravo", &[0], &[1], false),
        crate::tests::common::target(2, "charlie", &[0, 3], &[2], false),
        crate::tests::common::target(3, "delta", &[3, 5], &[3, 5], false),
        crate::tests::common::target(4, "echo", &[3, 5], &[4], false),
        crate::tests::common::target(5, "foxtrot", &[1, 2], &[6], false),
        crate::tests::common::target(6, "golf", &[4], &[7], false),
        crate::tests::common::target(7, "hotel", &[6, 7], &[8], false),
        crate::tests::common::target(8, "india", &[8], &[9], false),
        crate::tests::common::target(9, "juliet", &[], &[10], false),
        crate::tests::common::target(10, "kilo", &[10], &[11], false),
        crate::tests::common::target(11, "lima", &[11], &[], false),
    ];
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);

    let plan = resolver.resolve(&["india"]).expect("golden resolve");
    assert_eq!(plan.order, vec![0, 1, 3, 2, 4, 5, 6, 7, 8]);
    assert_eq!(
        plan.target_names.join("|"),
        "alpha|bravo|delta|charlie|echo|foxtrot|golf|hotel|india"
    );

    // Seeding the disjoint component orders only that leg, with the same
    // in-degree derivation over a different subset.
    let lima_plan = resolver.resolve(&["lima"]).expect("lima resolve");
    assert_eq!(lima_plan.order, vec![9, 10, 11]);
    assert_eq!(lima_plan.target_names.join("|"), "juliet|kilo|lima");
}

#[test]
fn execution_plan_targets_resolves_without_caller_boilerplate() {
    let targets = crate::tests::common::linear_chain();
    let reg = make_registry(targets);
    let resolver = DependencyResolver::new(&reg);
    let plan = resolver.resolve(&["build"]).expect("resolves");
    let resolved = plan.targets(&reg);
    assert_eq!(resolved.len(), plan.len());
    assert!(resolved.iter().any(|t| &*t.name == "build"));
}

/// An essential healthy winner alongside a broken loser: the loser's
/// missing prerequisite must not refuse the valid selection. Narrowing
/// prefers the essential winner; the broken alternative stays out.
#[test]
fn test_narrow_one_broken_loser_does_not_refuse_healthy_winner() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "ship", TargetType::File, &["review"], &[], false),
            (1, "good_reviewer", TargetType::File, &[], &["review"], true),
            (
                2,
                "broken_reviewer",
                TargetType::File,
                &["missing_thing"],
                &["review"],
                false,
            ),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(true);
    let plan = resolver
        .resolve(&["ship"])
        .expect("healthy winner selected");
    assert!(plan.target_names.contains(&"ship".to_string()));
    assert!(plan.target_names.contains(&"good_reviewer".to_string()));
    assert!(
        !plan.target_names.contains(&"broken_reviewer".to_string()),
        "broken loser stays out: {:?}",
        plan.target_names
    );
}

/// The same broken loser explicitly requested still fails: an explicit
/// root must satisfy its own prerequisites (no silent fallback to the
/// healthy winner).
#[test]
fn test_narrow_one_explicitly_requested_loser_still_fails() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "ship", TargetType::File, &["review"], &[], false),
            (1, "good_reviewer", TargetType::File, &[], &["review"], true),
            (
                2,
                "broken_reviewer",
                TargetType::File,
                &["missing_thing"],
                &["review"],
                false,
            ),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(true);
    let err = resolver.resolve(&["broken_reviewer"]).unwrap_err();
    assert!(
        matches!(err, ResolverError::MissingDependency(_)),
        "explicit broken root fails closed, got {err:?}"
    );
}

/// A genuine missing prerequisite on the chosen target is a typed error
/// naming the requirement — not a discovery artifact.
#[test]
fn test_narrow_one_missing_prereq_on_winner_is_typed() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "ship", TargetType::File, &["review"], &[], false),
            (
                1,
                "only_reviewer",
                TargetType::File,
                &["gone"],
                &["review"],
                false,
            ),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(true);
    let err = resolver.resolve(&["ship"]).unwrap_err();
    match err {
        ResolverError::MissingDependency(msg) => {
            assert!(
                msg.contains("only_reviewer"),
                "error names the chosen target, got {msg:?}"
            );
        }
        other => panic!("expected MissingDependency, got {other:?}"),
    }
}

/// Re-entry without the losing edge: `stun_stoat` loses the `confuse`
/// contest to `confuse_bee` but runs as the sole provider of
/// `stun_grenade`. The selected `confuse` edge belongs to the winner only —
/// reusing the losing edge would manufacture a cycle (`consumer → helper →
/// stun_stoat → consumer`) and refuse the plan.
#[test]
fn test_narrow_one_reentry_without_losing_edge() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "winner", TargetType::File, &[], &["k"], true),
            (1, "loser", TargetType::File, &["n"], &["k", "j"], false),
            (2, "consumer", TargetType::File, &["k"], &["m"], false),
            (3, "helper", TargetType::File, &["m"], &["n"], false),
            (4, "downstream", TargetType::File, &["j"], &[], false),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let plan = resolver
        .resolve(&["consumer", "downstream"])
        .expect("no manufactured cycle");
    // The loser runs (sole provider of `j`) but orders after its own
    // prerequisites — it cannot regain the losing `k` edge, which would
    // have forced it before `consumer` and closed the cycle.
    assert_eq!(
        plan.target_names,
        vec![
            "winner".to_string(),
            "consumer".to_string(),
            "helper".to_string(),
            "loser".to_string(),
            "downstream".to_string(),
        ],
        "selected edges order the plan: {:?}",
        plan.target_names
    );
}

/// A genuine selected cycle is still a typed cycle error.
#[test]
fn test_narrow_one_real_selected_cycle_errors() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "a", TargetType::File, &["q"], &["p"], false),
            (1, "b", TargetType::File, &["p"], &["q"], false),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let err = resolver.resolve(&["a"]).unwrap_err();
    assert!(
        matches!(err, ResolverError::CircularDependency),
        "selected cycle stays a cycle error, got {err:?}"
    );
}

/// An implicit-name binding carries its edge: with no registered provider
/// for `tool`, the same-named target serves it and orders before its
/// consumer. The abstract seed forces the narrowing fixpoint (the
/// uncontested fast path delegates to build-graph semantics).
#[test]
fn test_narrow_one_implicit_name_binding_orders_edge() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "consumer", TargetType::File, &["tool"], &[], false),
            (1, "tool", TargetType::File, &[], &[], false),
            (2, "goal", TargetType::Abstract, &[], &[], false),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(true);
    let plan = resolver
        .resolve(&["goal", "consumer"])
        .expect("implicit binding");
    assert!(plan.target_names.contains(&"tool".to_string()));
    assert!(
        plan.target_names.iter().position(|n| n == "tool").unwrap()
            < plan
                .target_names
                .iter()
                .position(|n| n == "consumer")
                .unwrap(),
        "tool orders before its consumer: {:?}",
        plan.target_names
    );
}

/// Permutation stability: seed order never changes the selected plan.
#[test]
fn test_narrow_one_seed_permutation_stable() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "winner", TargetType::File, &[], &["k"], true),
            (1, "loser", TargetType::File, &["n"], &["k", "j"], false),
            (2, "consumer", TargetType::File, &["k"], &["m"], false),
            (3, "helper", TargetType::File, &["m"], &["n"], false),
            (4, "downstream", TargetType::File, &["j"], &[], false),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let a = resolver
        .resolve(&["consumer", "downstream"])
        .expect("order one");
    let b = resolver
        .resolve(&["downstream", "consumer"])
        .expect("order two");
    assert_eq!(
        a.target_names, b.target_names,
        "seed permutation must not change the plan"
    );
    assert_eq!(a.order, b.order);
}

/// Deterministic errors: ambiguity and missing-provider reports are stable
/// across repeated resolves (no HashMap-order leakage into messages).
#[test]
fn test_narrow_one_errors_deterministic_across_runs() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "consumer", TargetType::File, &["animal"], &[], false),
            (
                1,
                "provider_a",
                TargetType::Abstract,
                &[],
                &["animal"],
                false,
            ),
            (
                2,
                "provider_b",
                TargetType::Abstract,
                &[],
                &["animal"],
                false,
            ),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let first = format!("{:?}", resolver.resolve(&["consumer"]).unwrap_err());
    for _ in 0..8 {
        let again = format!("{:?}", resolver.resolve(&["consumer"]).unwrap_err());
        assert_eq!(first, again, "error report must be deterministic");
    }
}

/// Two consumers share a contested capability while the loser re-enters
/// through an independent capability: every consumer binds the winner.
#[test]
fn test_narrow_one_multi_consumer_binds_winner_for_all() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "winner", TargetType::File, &[], &["cap_x"], true),
            (
                1,
                "loser",
                TargetType::File,
                &["consumer_b"],
                &["cap_x", "cap_other"],
                false,
            ),
            (2, "consumer_a", TargetType::File, &["cap_x"], &[], false),
            (3, "consumer_b", TargetType::File, &["cap_x"], &[], false),
            (
                4,
                "seed_other",
                TargetType::File,
                &["cap_other"],
                &[],
                false,
            ),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let plan = resolver
        .resolve(&["consumer_a", "seed_other"])
        .expect("multi-consumer resolves");
    for n in ["winner", "consumer_a", "consumer_b", "loser", "seed_other"] {
        assert!(
            plan.target_names.contains(&n.to_string()),
            "has {n}: {:?}",
            plan.target_names
        );
    }
    let pos = |n: &str| plan.target_names.iter().position(|x| x == n).unwrap();
    assert!(pos("winner") < pos("consumer_a"));
    assert!(pos("winner") < pos("consumer_b"));
    assert!(pos("consumer_b") < pos("loser"));
    assert!(pos("loser") < pos("seed_other"));
}

/// An already-satisfied consumer still binds the winner, not the loser.
#[test]
fn test_narrow_one_already_satisfied_consumer_binds_winner() {
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    register_targets(
        &mut reg,
        &caps,
        &[
            (0, "winner", TargetType::File, &[], &["cap_x"], true),
            (
                1,
                "loser",
                TargetType::File,
                &["consumer_b"],
                &["cap_x", "cap_other"],
                false,
            ),
            (2, "consumer_b", TargetType::File, &["cap_x"], &[], false),
            (
                3,
                "seed_other",
                TargetType::File,
                &["cap_other"],
                &[],
                false,
            ),
        ],
    );
    let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(false);
    let plan = resolver
        .resolve(&["winner", "consumer_b", "seed_other"])
        .expect("satisfied consumer resolves");
    let pos = |n: &str| plan.target_names.iter().position(|x| x == n).unwrap();
    assert!(pos("winner") < pos("consumer_b"));
    assert!(pos("consumer_b") < pos("loser"));
    assert!(pos("loser") < pos("seed_other"));
}

/// Implicit-name providers order identically in strict and lenient modes.
#[test]
fn test_narrow_one_implicit_name_parity_strict_lenient() {
    for strict in [true, false] {
        let mut reg = TargetRegistry::new();
        let caps = CapabilityInterner::new();
        register_targets(
            &mut reg,
            &caps,
            &[
                (0, "app", TargetType::File, &["helper"], &[], false),
                (1, "helper", TargetType::File, &[], &[], false),
            ],
        );
        let resolver = DependencyResolver::with_narrowing(&reg, &caps).with_strict(strict);
        let plan = resolver.resolve(&["app"]).expect("implicit resolves");
        assert!(plan.target_names.contains(&"helper".to_string()));
        let pos = |n: &str| plan.target_names.iter().position(|x| x == n).unwrap();
        assert!(
            pos("helper") < pos("app"),
            "strict={strict}: {:?}",
            plan.target_names
        );
    }
}

#[test]
fn narrow_one_keeps_loser_for_uncontested_capability() {
    // A target that loses one capability contest stays eligible for the
    // capabilities it still provides: P2 loses C1 to the essential P1 but
    // is the sole provider of C2, so the plan must contain both providers
    // with P1 ordering C1 and P2 ordering C2.
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    let entries: &[Entry<'_>] = &[
        (0, "p1", TargetType::File, &[], &["c1"], true),
        (1, "mid", TargetType::File, &["c2"], &["mid"], false),
        (2, "p2", TargetType::File, &[], &["c1", "c2"], false),
        (3, "app", TargetType::File, &["c1", "mid"], &[], false),
    ];
    register_targets(&mut reg, &caps, entries);
    let plan = DependencyResolver::with_narrowing(&reg, &caps)
        .resolve(&["app"])
        .expect("narrow one resolves");
    for name in ["p1", "p2", "mid", "app"] {
        assert!(
            plan.target_names.contains(&name.to_string()),
            "plan keeps {name}: {:?}",
            plan.target_names
        );
    }
    let pos = |name: &str| plan.target_names.iter().position(|n| n == name).unwrap();
    assert!(
        pos("p1") < pos("app"),
        "p1 orders c1: {:?}",
        plan.target_names
    );
    assert!(
        pos("p2") < pos("mid"),
        "p2 orders c2: {:?}",
        plan.target_names
    );
}

#[test]
fn narrow_one_selects_transitive_abstract_provider() {
    // A concrete seed depending through a single-provider chain on an
    // abstract node must still narrow the abstract node's contested
    // self-named capability: only the essential ToolFast is selected.
    let mut reg = TargetRegistry::new();
    let caps = CapabilityInterner::new();
    let entries: &[Entry<'_>] = &[
        (0, "toolfast", TargetType::File, &[], &["tool"], true),
        (1, "toolslow", TargetType::File, &[], &["tool"], false),
        (2, "tool", TargetType::Abstract, &[], &["k"], false),
        (3, "app", TargetType::File, &["k"], &[], false),
    ];
    register_targets(&mut reg, &caps, entries);
    let plan = DependencyResolver::with_narrowing(&reg, &caps)
        .resolve(&["app"])
        .expect("narrow one resolves");
    assert!(
        plan.target_names.contains(&"toolfast".to_string()),
        "essential provider selected: {:?}",
        plan.target_names
    );
    assert!(
        !plan.target_names.contains(&"toolslow".to_string()),
        "losing provider excluded: {:?}",
        plan.target_names
    );
}
