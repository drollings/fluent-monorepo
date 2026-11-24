use super::{GraphIndex, HarvestInput, ResolutionMethod};

// Resolution labels name the producer's uncertainty about identity
// resolution (producer-confidence axis). They are never a correctness
// verdict: only the M5 fixture measures the task-value axis.

fn rust_input(path: &str, text: &str) -> HarvestInput {
    HarvestInput {
        path: path.to_string(),
        format: "rust".to_string(),
        text: text.to_string(),
    }
}

fn build(files: &[(&str, &str)]) -> GraphIndex {
    let inputs: Vec<HarvestInput> = files
        .iter()
        .map(|(path, text)| rust_input(path, text))
        .collect();
    GraphIndex::build(&inputs, &["/repo".to_string()]).expect("build")
}

fn edge_resolution(graph: &GraphIndex, callee: &str) -> (ResolutionMethod, Vec<String>) {
    let edges: Vec<_> = graph
        .call_edges()
        .iter()
        .filter(|edge| edge.callee == callee)
        .collect();
    assert_eq!(edges.len(), 1, "one edge per call site: {callee}");
    (edges[0].resolution, edges[0].callee_files.clone())
}

#[test]
fn unique_callee_labels_unique() {
    let graph = build(&[
        ("/repo/caller.rs", "fn outer() {\n    inner();\n}\n"),
        ("/repo/callee.rs", "pub fn inner() {}\n"),
    ]);
    let (resolution, files) = edge_resolution(&graph, "inner");
    assert_eq!(resolution, ResolutionMethod::Unique);
    assert!(resolution.is_unique());
    assert_eq!(files, vec!["/repo/callee.rs".to_string()]);
}

#[test]
fn homonym_callee_labels_count_and_fans_out() {
    let graph = build(&[
        ("/repo/caller.rs", "fn outer() {\n    dup();\n}\n"),
        ("/repo/a.rs", "pub fn dup() {}\n"),
        ("/repo/b.rs", "pub fn dup() {}\n"),
        ("/repo/c.rs", "pub fn dup() {}\n"),
    ]);
    let (resolution, files) = edge_resolution(&graph, "dup");
    assert_eq!(resolution, ResolutionMethod::Homonym { count: 3 });
    assert!(!resolution.is_unique());
    // Expand, never narrow: every candidate file stays reachable.
    assert_eq!(
        files,
        vec![
            "/repo/a.rs".to_string(),
            "/repo/b.rs".to_string(),
            "/repo/c.rs".to_string(),
        ]
    );
    for candidate in &files {
        assert!(
            graph
                .file_dependencies("/repo/caller.rs")
                .contains(candidate),
            "homonym target stays a dependent: {candidate}"
        );
    }
}

#[test]
fn undefined_callee_labels_unresolved() {
    let graph = build(&[("/repo/caller.rs", "fn outer() {\n    ghost();\n}\n")]);
    let (resolution, files) = edge_resolution(&graph, "ghost");
    assert_eq!(resolution, ResolutionMethod::Unresolved);
    assert!(!resolution.is_unique());
    assert!(files.is_empty(), "expected empty");
}

#[test]
fn self_only_callee_labels_unique() {
    // One definition site exists (the caller itself): resolution is
    // certain and the definition file stays listed, so same-file
    // callers resolve instead of dropping on the empty file list.
    let graph = build(&[("/repo/solo.rs", "fn s() {\n    s();\n}\n")]);
    let (resolution, files) = edge_resolution(&graph, "s");
    assert_eq!(resolution, ResolutionMethod::Unique);
    assert_eq!(files, vec!["/repo/solo.rs".to_string()]);
}

#[test]
fn expansion_fan_out_unchanged_labels_ride_along() {
    let graph = build(&[
        ("/repo/caller.rs", "fn outer() {\n    inner();\n}\n"),
        ("/repo/callee.rs", "pub fn inner() {}\n"),
    ]);
    let edges = graph.expand_shallow(&["/repo/callee.rs".to_string()]);
    assert_eq!(edges.len(), 1);
    let edge = &edges[0];
    assert_eq!(edge.file, "/repo/caller.rs");
    assert_eq!(edge.anchor, "/repo/callee.rs");
    assert_eq!(edge.via, "inner");
    assert_eq!(edge.resolution, ResolutionMethod::Unique);
    assert!(edge.resolution.render_note().is_none());
}

#[test]
fn render_note_names_ambiguity_only() {
    assert!(ResolutionMethod::Unique.render_note().is_none());
    assert_eq!(
        ResolutionMethod::Homonym { count: 3 }.render_note(),
        Some("ambiguous: 3 candidates".to_string())
    );
    assert_eq!(
        ResolutionMethod::Unresolved.render_note(),
        Some("unresolved".to_string())
    );
}

// Resolution calibration: Rust path arms. Resolution claims a file that
// exists; the control group below must never resolve.

fn import_resolution(
    graph: &GraphIndex,
    specifier: &str,
) -> (Option<String>, crate::graph_index::EdgeTier) {
    let edges: Vec<_> = graph
        .import_edges()
        .iter()
        .filter(|edge| edge.specifier == specifier)
        .collect();
    assert_eq!(edges.len(), 1, "one edge per specifier: {specifier}");
    (edges[0].resolved_file.clone(), edges[0].tier)
}

#[test]
fn crate_path_resolves_to_sibling_file_and_tier() {
    let graph = build(&[
        ("/repo/pkg/src/lib.rs", "pub mod a;\n"),
        ("/repo/pkg/src/a.rs", "pub struct Thing;\n"),
        (
            "/repo/pkg/src/sub/b.rs",
            "use crate::a::Thing;\npub fn b() -> u32 {\n    1\n}\n",
        ),
    ]);
    let (resolved, tier) = import_resolution(&graph, "crate::a::Thing");
    assert_eq!(resolved, Some("/repo/pkg/src/a.rs".to_string()));
    assert_eq!(tier, crate::graph_index::EdgeTier::Resolved);
}

#[test]
fn super_path_resolves_upward() {
    let graph = build(&[
        ("/repo/pkg/src/lib.rs", "pub mod sub;\n"),
        ("/repo/pkg/src/sub/a.rs", "pub struct Thing;\n"),
        (
            "/repo/pkg/src/sub/deep/b.rs",
            "use super::super::a::Thing;\npub fn b() -> u32 {\n    1\n}\n",
        ),
    ]);
    let (resolved, _) = import_resolution(&graph, "super::super::a::Thing");
    assert_eq!(resolved, Some("/repo/pkg/src/sub/a.rs".to_string()));
}

#[test]
fn self_path_resolves_same_dir() {
    // `self::` in a module-root file names children beside it.
    let graph = build(&[
        ("/repo/pkg/src/lib.rs", "pub mod sub;\n"),
        (
            "/repo/pkg/src/sub/mod.rs",
            "use self::a::Thing;\npub fn sub() -> u32 {\n    1\n}\n",
        ),
        ("/repo/pkg/src/sub/a.rs", "pub struct Thing;\n"),
    ]);
    let (resolved, _) = import_resolution(&graph, "self::a::Thing");
    assert_eq!(resolved, Some("/repo/pkg/src/sub/a.rs".to_string()));
}

#[test]
fn workspace_crate_first_segment_resolves_across_roots() {
    let graph = build(&[
        ("/repo/src/fluent-wvr/src/lib.rs", "pub mod prelude;\n"),
        ("/repo/src/fluent-wvr/src/prelude.rs", "pub fn run() {}\n"),
        (
            "/repo/src/app/src/main.rs",
            "use fluent_wvr::prelude;\npub fn main() {}\n",
        ),
    ]);
    let (resolved, tier) = import_resolution(&graph, "fluent_wvr::prelude");
    assert_eq!(
        resolved,
        Some("/repo/src/fluent-wvr/src/prelude.rs".to_string())
    );
    assert_eq!(tier, crate::graph_index::EdgeTier::Resolved);
}

#[test]
fn glob_statement_forms_resolve_to_module_files() {
    let graph = build(&[
        ("/repo/pkg/src/lib.rs", "pub mod sub;\n"),
        ("/repo/pkg/src/sub/mod.rs", "pub struct Sub;\n"),
        (
            "/repo/pkg/src/sub/other.rs",
            "use super::*;\npub fn other() -> u32 {\n    1\n}\n",
        ),
        (
            "/repo/pkg/src/top.rs",
            "use crate::*;\npub fn top() -> u32 {\n    1\n}\n",
        ),
    ]);
    let (super_hit, _) = import_resolution(&graph, "use super::*;");
    assert_eq!(super_hit, Some("/repo/pkg/src/sub/mod.rs".to_string()));
    let (crate_hit, _) = import_resolution(&graph, "use crate::*;");
    assert_eq!(crate_hit, Some("/repo/pkg/src/lib.rs".to_string()));
}

#[test]
fn external_and_bare_specifiers_stay_unresolved_control() {
    // Control group: std, third-party, and bare identifiers must never
    // resolve. A failure here vetoes the whole milestone.
    let graph = build(&[
        ("/repo/pkg/src/lib.rs", "pub fn lib() {}\n"),
        (
            "/repo/pkg/src/a.rs",
            "use std::sync::Arc;\nuse serde::Serialize;\nuse serde::Serialize;\npub fn a() {}\n",
        ),
    ]);
    for specifier in ["std::sync::Arc", "serde::Serialize"] {
        let edges: Vec<_> = graph
            .import_edges()
            .iter()
            .filter(|edge| edge.specifier == specifier)
            .collect();
        assert_eq!(edges.len(), 1, "specifier harvested: {specifier}");
        assert!(
            edges[0].resolved_file.is_none(),
            "control must stay unresolved: {specifier}"
        );
        assert_eq!(edges[0].tier, crate::graph_index::EdgeTier::Syntactic);
    }
}

#[test]
fn rootless_crate_path_stays_unresolved_control() {
    // No lib.rs/main.rs in the set: `crate::` has no anchor and must
    // not guess.
    let graph = build(&[(
        "/repo/loose/b.rs",
        "use crate::a::Thing;\npub fn b() -> u32 {\n    1\n}\n",
    )]);
    let edges: Vec<_> = graph
        .import_edges()
        .iter()
        .filter(|edge| edge.specifier == "crate::a::Thing")
        .collect();
    assert_eq!(edges.len(), 1);
    assert!(edges[0].resolved_file.is_none());
}

#[test]
fn ambiguous_multi_hit_stays_unresolved_control() {
    // Two crate dirs with the same normalized name: the first segment
    // matches twice, so the edge stays unresolved rather than picking
    // one.
    let graph = build(&[
        ("/repo/one/llm/src/lib.rs", "pub mod a;\n"),
        ("/repo/one/llm/src/a.rs", "pub struct A;\n"),
        ("/repo/two/llm/src/lib.rs", "pub mod a;\n"),
        ("/repo/two/llm/src/a.rs", "pub struct A;\n"),
        ("/repo/app/src/main.rs", "use llm::a;\npub fn main() {}\n"),
    ]);
    let edges: Vec<_> = graph
        .import_edges()
        .iter()
        .filter(|edge| edge.specifier == "llm::a")
        .collect();
    assert_eq!(edges.len(), 1);
    assert!(
        edges[0].resolved_file.is_none(),
        "ambiguity must not resolve: {:?}",
        edges[0].resolved_file
    );
}

#[test]
fn self_hit_reads_unresolved() {
    // A module declaration naming the file itself is not a dependency.
    let graph = build(&[("/repo/d/foo.rs", "mod foo;\npub fn foo() {}\n")]);
    let edges: Vec<_> = graph
        .import_edges()
        .iter()
        .filter(|edge| edge.specifier == "mod:foo")
        .collect();
    assert_eq!(edges.len(), 1);
    assert!(edges[0].resolved_file.is_none());
}
