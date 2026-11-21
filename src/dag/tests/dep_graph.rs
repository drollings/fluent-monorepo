use super::*;

#[test]
fn test_register_and_contains() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();
    g.register(&"c", &[], &[]).unwrap();

    assert!(g.contains(&"a"));
    assert!(g.contains(&"b"));
    assert!(g.contains(&"c"));
    assert!(!g.contains(&"z"));
    assert_eq!(g.len(), 3);
    assert!(!g.is_empty(), "expected non-empty");
}

#[test]
fn test_duplicate_register_errors() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &[]).unwrap();
    let err = g.register(&"a", &[], &[]).unwrap_err();
    assert!(matches!(err, GraphError::DuplicateNode(_)));
}

#[test]
fn test_deps_and_provides_of() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"compile", &["header"], &["object"]).unwrap();

    assert_eq!(g.deps_of(&"compile"), Some(&["header"][..]));
    assert_eq!(g.provides_of(&"compile"), Some(&["object"][..]));
    assert_eq!(g.deps_of(&"missing"), None);
    assert_eq!(g.provides_of(&"missing"), None);

    // Node with no deps/provides
    g.register(&"noop", &[], &[]).unwrap();
    assert_eq!(g.deps_of(&"noop"), Some(&[][..]));
    assert_eq!(g.provides_of(&"noop"), Some(&[][..]));
}

#[test]
fn test_dependents_of_linear_chain() {
    // A provides "x", B depends on "x" and provides "y", C depends on "y"
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();
    g.register(&"c", &["y"], &[]).unwrap();

    let deps = g.dependents_of(&"a");
    assert!(deps.contains(&"b"));
    assert!(deps.contains(&"c"));
    assert_eq!(deps.len(), 2);
}

#[test]
fn test_dependents_of_diamond() {
    // A → B, A → C, B → D, C → D
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();
    g.register(&"c", &["x"], &["z"]).unwrap();
    g.register(&"d", &["y", "z"], &[]).unwrap();

    let deps = g.dependents_of(&"a");
    assert!(deps.contains(&"b"));
    assert!(deps.contains(&"c"));
    assert!(deps.contains(&"d"));
    assert_eq!(deps.len(), 3);
}

#[test]
fn test_dependents_of_no_dependents() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &[], &[]).unwrap();

    let deps = g.dependents_of(&"a");
    assert!(deps.is_empty(), "expected empty");
}

#[test]
fn test_dependents_of_cycle_logs_warn_returns_partial() {
    // A ↔ B cycle: A provides "a_provides", depends on "b_provides";
    // B provides "b_provides", depends on "a_provides".
    // dependents_of("A") should not panic or hang; it should return
    // [B] (the direct dependent) and emit a warn for the back-edge.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &["b_provides"], &["a_provides"]).unwrap();
    g.register(&"b", &["a_provides"], &["b_provides"]).unwrap();

    let deps = g.dependents_of(&"a");
    assert!(deps.contains(&"b"));
    // The back-edge to "a" is detected and warned, not returned.
    assert!(!deps.contains(&"a"));
}

#[test]
fn test_dependents_of_multi_asset_no_false_cycle() {
    // Regression: a single provider node provides two assets that the
    // same downstream node depends on. This is NOT a cycle — the
    // dependent should appear exactly once, and no spurious cycle
    // warning should fire.
    //
    // Before the fix, `active_path` was updated at push time, so the
    // second edge to "link" found it already in `active_path` and
    // logged a false "dependency cycle detected" warning.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"compile", &[], &["object", "debug_symbols"])
        .unwrap();
    g.register(&"link", &["object", "debug_symbols"], &[])
        .unwrap();

    let deps = g.dependents_of(&"compile");
    assert_eq!(
        deps.len(),
        1,
        "link should appear exactly once, got: {deps:?}"
    );
    assert!(deps.contains(&"link"));
}

#[test]
fn test_unresolved_deps_finds_missing_asset() {
    // "debug_symbols" is depended on by "link" but provided by no
    // registered node — it's an unsatisfiable dependency.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"compile", &[], &["object"]).unwrap();
    g.register(&"link", &["object", "debug_symbols"], &[])
        .unwrap();

    let unresolved = g.unresolved_deps();
    assert_eq!(unresolved, vec!["debug_symbols"]);
}

#[test]
fn test_ready_nodes_all_satisfied() {
    // A provides "x", B depends on "x". satisfied = {"x"}.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &[]).unwrap();

    let satisfied: HashSet<&str> = ["x"].into_iter().collect();
    let ready = g.ready_nodes(&satisfied);
    // A has no deps → always ready. B's deps satisfied → ready.
    assert!(ready.contains(&"a"));
    assert!(ready.contains(&"b"));
}

#[test]
fn test_ready_nodes_none_satisfied() {
    // B depends on "x", no one provides "x" yet. satisfied = {}.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &[]).unwrap();
    g.register(&"b", &["x"], &[]).unwrap();

    let satisfied: HashSet<&str> = HashSet::new();
    let ready = g.ready_nodes(&satisfied);
    // Only A (no deps) is ready. B's dep "x" is not satisfied.
    assert!(ready.contains(&"a"));
    assert!(!ready.contains(&"b"));
}

#[test]
fn test_is_ready_partial() {
    // B depends on ["x", "y"]. satisfied = {"x"}.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"b", &["x", "y"], &[]).unwrap();

    let partial: HashSet<&str> = ["x"].into_iter().collect();
    assert!(!g.is_ready(&"b", &partial));

    let full: HashSet<&str> = ["x", "y"].into_iter().collect();
    assert!(g.is_ready(&"b", &full));
}

#[test]
fn test_is_ready_unregistered_node() {
    let g: DependencyGraph<&str> = DependencyGraph::new();
    let satisfied: HashSet<&str> = HashSet::new();
    assert!(!g.is_ready(&"missing", &satisfied));
}

#[test]
fn test_topo_sort_linear() {
    // A → B → C
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();
    g.register(&"c", &["y"], &[]).unwrap();

    let order = g.topo_sort().unwrap();
    assert_eq!(order.len(), 3);
    assert_eq!(order[0], "a");
    assert_eq!(order[1], "b");
    assert_eq!(order[2], "c");
}

#[test]
fn test_topo_sort_diamond() {
    // A → B, A → C, B → D, C → D
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();
    g.register(&"c", &["x"], &["z"]).unwrap();
    g.register(&"d", &["y", "z"], &[]).unwrap();

    let order = g.topo_sort().unwrap();
    assert_eq!(order.len(), 4);
    assert_eq!(order[0], "a");
    assert_eq!(order[3], "d");
    // B and C are in positions 1 and 2 (in some order).
    assert!(order.contains(&"b"));
    assert!(order.contains(&"c"));
}

#[test]
fn test_topo_sort_cycle_errors() {
    // A ↔ B
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &["b_provides"], &["a_provides"]).unwrap();
    g.register(&"b", &["a_provides"], &["b_provides"]).unwrap();

    let result = g.topo_sort();
    assert!(matches!(result, Err(GraphError::CircularDependency(_))));
}

#[test]
fn test_topo_sort_from_roots() {
    // A → B → C, plus unrelated X → Y.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["a_out"]).unwrap();
    g.register(&"b", &["a_out"], &["b_out"]).unwrap();
    g.register(&"c", &["b_out"], &[]).unwrap();
    g.register(&"x", &[], &["x_out"]).unwrap();
    g.register(&"y", &["x_out"], &[]).unwrap();

    let order = g.topo_sort_from(&["c"]).unwrap();
    assert_eq!(order.len(), 3);
    assert!(order.contains(&"a"));
    assert!(order.contains(&"b"));
    assert!(order.contains(&"c"));
    assert!(!order.contains(&"x"));
    assert!(!order.contains(&"y"));
    // a must come before b, b before c
    let pos_a = order.iter().position(|n| n == &"a").unwrap();
    let pos_b = order.iter().position(|n| n == &"b").unwrap();
    let pos_c = order.iter().position(|n| n == &"c").unwrap();
    assert!(pos_a < pos_b);
    assert!(pos_b < pos_c);
}

#[test]
fn test_topo_sort_from_empty_roots() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();

    let order = g.topo_sort_from(&[]).unwrap();
    assert!(order.is_empty(), "expected empty");
}

#[test]
fn test_topo_sort_self_loop_skipped() {
    // A node that depends on an asset it also provides must not
    // create a self-edge (which would deadlock the sort).
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &["x"], &["x"]).unwrap();
    g.register(&"b", &[], &["x"]).unwrap();

    let order = g.topo_sort().unwrap();
    assert_eq!(order.len(), 2);
}

#[test]
fn test_topo_sort_empty_graph() {
    let g: DependencyGraph<&str> = DependencyGraph::new();
    let order = g.topo_sort().unwrap();
    assert!(order.is_empty(), "expected empty");
}

#[test]
fn test_topo_sort_deterministic() {
    // Multiple nodes with no deps: output must be sorted.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"c", &[], &[]).unwrap();
    g.register(&"a", &[], &[]).unwrap();
    g.register(&"b", &[], &[]).unwrap();

    let order = g.topo_sort().unwrap();
    assert_eq!(order, vec!["a", "b", "c"]);
}

/// Determinism golden over a 12-node graph exercising every edge-derivation
/// shape at once: duplicate providers for one asset (`data` and `fixture`
/// both provide `"fixture"`), a repeated dependency entry (`build` lists
/// `"gen"` twice, so it carries in-degree 2 from the same provider), a
/// self-loop (`cache` provides what it depends on — skipped), an unresolved
/// dependency (`audit` needs `"nowhere"`, provided by no node — edge
/// skipped), and disjoint components (`idle`) that leave the subset when
/// sorting from roots. The exact joined order strings are the contract:
/// any change to in-degree seeding, adjacency building, or the Kahn loop
/// that alters this output is a behavior change.
fn golden_graph() -> DependencyGraph<&'static str> {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"deploy", &["dist", "attest"], &[]).unwrap();
    g.register(&"package", &["test"], &["dist"]).unwrap();
    g.register(&"test", &["build", "fixture"], &["test"])
        .unwrap();
    g.register(&"build", &["gen", "gen"], &["build"]).unwrap();
    g.register(&"gen", &["schema"], &["gen"]).unwrap();
    g.register(&"schema", &[], &["schema"]).unwrap();
    g.register(&"fixture", &["data"], &["fixture"]).unwrap();
    g.register(&"data", &[], &["data", "fixture"]).unwrap();
    g.register(&"attest", &["dist"], &["attest"]).unwrap();
    g.register(&"audit", &["nowhere"], &["audit-out"]).unwrap();
    g.register(&"cache", &["cache"], &["cache"]).unwrap();
    g.register(&"idle", &[], &["idle-out"]).unwrap();
    g
}

#[test]
fn test_topo_sort_determinism_golden() {
    let g = golden_graph();

    let full = g.topo_sort().unwrap();
    assert_eq!(
        full.join("|"),
        "audit|cache|data|fixture|idle|schema|gen|build|test|package|attest|deploy"
    );

    let from_deploy = g.topo_sort_from(&["deploy"]).unwrap();
    assert_eq!(
        from_deploy.join("|"),
        "data|fixture|schema|gen|build|test|package|attest|deploy"
    );

    let from_idle = g.topo_sort_from(&["idle"]).unwrap();
    assert_eq!(from_idle.join("|"), "idle");
}

#[test]
fn test_default_is_empty() {
    let g: DependencyGraph<&str> = DependencyGraph::default();
    assert!(g.is_empty(), "expected empty");
    assert_eq!(g.len(), 0);
}

#[test]
fn test_nodes_preserves_insertion_order() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"c", &[], &[]).unwrap();
    g.register(&"a", &[], &[]).unwrap();
    g.register(&"b", &[], &[]).unwrap();

    assert_eq!(g.nodes(), &["c", "a", "b"]);
}

#[test]
fn test_unregister_drops_edges_both_directions() {
    // Linear chain a -x-> b -y-> c (b provides y, c needs y).
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();
    g.register(&"c", &["y"], &[]).unwrap();
    assert_eq!(g.dependents_of(&"a").len(), 2);

    assert!(g.unregister(&"b"));
    assert!(!g.contains(&"b"));
    assert_eq!(g.len(), 2);
    assert_eq!(g.deps_of(&"b"), None);
    assert_eq!(g.provides_of(&"b"), None);
    // Forward reachability is gone: nothing depends through b anymore.
    assert!(g.dependents_of(&"a").is_empty(), "expected empty");
    // Backward reachability is gone too: b no longer resolves c's dep.
    assert!(g.unresolved_deps().contains(&"y"));
    // Survivors keep their own rows untouched.
    assert_eq!(g.deps_of(&"c"), Some(&["y"][..]));
    assert_eq!(g.nodes(), &["a", "c"]);
}

#[test]
fn test_unregister_absent_is_noop() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();

    assert!(!g.unregister(&"missing"));
    assert_eq!(g.len(), 1);
    assert!(g.contains(&"a"));
    assert_eq!(g.dependents_of(&"missing"), Vec::<&str>::new());
}

#[test]
fn test_reregister_after_unregister_succeeds() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();

    assert!(g.unregister(&"b"));
    // Re-registering the same node must not see a stale DuplicateNode.
    g.register(&"b", &["x"], &["z"]).unwrap();
    assert!(g.contains(&"b"));
    assert_eq!(g.provides_of(&"b"), Some(&["z"][..]));
    assert!(g.dependents_of(&"a").contains(&"b"));
}

#[test]
fn test_unregister_cycle_member_stays_answerable() {
    // a provides x needs y; b provides y needs x: a real cycle.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &["y"], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();
    // Reachability must terminate despite the cycle.
    assert!(g.dependents_of(&"a").contains(&"b"));

    assert!(g.unregister(&"a"));
    assert!(g.dependents_of(&"b").is_empty(), "expected empty");
    // Ordering over the remainder still works.
    assert_eq!(g.topo_sort().unwrap(), vec!["b"]);
}

#[test]
fn test_direct_dependents_is_single_hop() {
    // Chain a -x-> b -y-> c plus a second direct dependent d -x-> a.
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &["y"]).unwrap();
    g.register(&"c", &["y"], &[]).unwrap();
    g.register(&"d", &["x"], &[]).unwrap();

    assert_eq!(g.direct_dependents(&"a"), vec!["b", "d"]);
    assert_eq!(g.direct_dependents(&"b"), vec!["c"]);
    assert!(g.direct_dependents(&"c").is_empty(), "expected empty");
}

#[test]
fn test_direct_dependents_absent_and_self() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &["x"], &["x"]).unwrap();
    assert!(g.direct_dependents(&"missing").is_empty(), "expected empty");
    // Self-loop: the node itself is never its own direct dependent.
    assert!(g.direct_dependents(&"a").is_empty(), "expected empty");
}

#[test]
fn test_direct_dependents_survive_unregister() {
    let mut g: DependencyGraph<&str> = DependencyGraph::new();
    g.register(&"a", &[], &["x"]).unwrap();
    g.register(&"b", &["x"], &[]).unwrap();
    assert!(g.unregister(&"b"));
    assert!(g.direct_dependents(&"a").is_empty(), "expected empty");
}
