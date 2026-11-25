//! Rust-vs-C++ extraction parity audit: parallel fixture functions
//! in both languages must capture equal symbols and edges. Capture
//! equality means the same (name, kind, scope, callees) sets —
//! signatures and spellings stay language-native, never normalized.
//!
//! Constructors are out of the parallel core on purpose: Rust `new`
//! and the C++ self-named constructor are a filed naming difference
//! (gap G1, owned by the cross-language canonical-key work), pinned
//! separately below so the core verdict stays exact.
//!
//! Included via `#[path]` forwarder in `extractor/code.rs`. Every
//! other mismatch is a filed gap blocking cross-language work until
//! it is fixed or explicitly waived — never ridden along silently.

use crate::extractor::{ChunkOptions, ExtractSource};
use crate::search_types::FileKind;

fn harvest(
    format: &str,
    text: &str,
) -> (
    Vec<crate::extractor::PreparedFragment>,
    crate::extractor::code::HarvestedFile,
) {
    let mut parser = crate::ast_parser::AstParser::new();
    let extractor = crate::extractor::code::CodeExtractor;
    let source = ExtractSource {
        file_id: "parity".to_string(),
        text: text.to_string(),
        format: format.to_string(),
        kind: FileKind::Code,
    };
    let options = ChunkOptions {
        max_chunk_chars: 3600,
        chunk_overlap_chars: 540,
    };
    let (fragments, harvested, _) = extractor
        .extract_with_harvest(&mut parser, &source, options)
        .expect("extract");
    (fragments, harvested)
}

/// Exactly-parallel core: a free function, a struct, and a scoped
/// method with a call edge — the same behavior in both languages.
const RUST_FIXTURE: &str = r"/// Adds two numbers.
pub fn parity_add(a: i32, b: i32) -> i32 {
    a + b
}

/// A running total.
pub struct ParityCounter {
    /// Current total.
    pub value: i32,
}

impl ParityCounter {
    /// Bumps the counter by a sum.
    pub fn bump(&mut self, a: i32, b: i32) {
        self.value = parity_add(self.value, parity_add(a, b));
    }
}
";

const CPP_FIXTURE: &str = r"/// Adds two numbers.
int parity_add(int a, int b) {
    return a + b;
}

/// A running total.
struct ParityCounter {
    /// Current total.
    int value;
    /// Bumps the counter by a sum.
    void bump(int a, int b) {
        value = parity_add(value, parity_add(a, b));
    }
};
";

/// Canonical capture projection: (name, kind, scope) rows with
/// callee sets unioned across same-name entities. The union is
/// load-bearing, not leniency: Rust splits struct and impl block
/// into two entities while C++ merges inline bodies into the
/// struct subtree, so per-name calls only agree after union (filed
/// as informational note G2 for the resolver, which must union
/// same-name entities the same way).
fn projection(
    fragments: &[crate::extractor::PreparedFragment],
    harvested: &crate::extractor::code::HarvestedFile,
) -> Vec<(String, String, String, Vec<String>)> {
    let mut calls_by_name: std::collections::HashMap<&str, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    for symbol in &harvested.symbols {
        if let Some(name) = symbol.name.as_deref() {
            calls_by_name
                .entry(name)
                .or_default()
                .extend(symbol.calls.iter().cloned());
        }
    }
    let mut out: std::collections::HashSet<(String, String, String, Vec<String>)> =
        std::collections::HashSet::new();
    for fragment in fragments {
        if let Some(crate::extractor::FragmentMetadata::Code {
            symbol_type,
            symbol_name: Some(name),
            scope,
            ..
        }) = &fragment.metadata
        {
            let mut calls: Vec<String> = calls_by_name
                .get(name.as_str())
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default();
            calls.sort();
            out.insert((
                name.clone(),
                format!("{symbol_type:?}"),
                scope.clone().unwrap_or_default(),
                calls,
            ));
        }
    }
    let mut out: Vec<(String, String, String, Vec<String>)> = out.into_iter().collect();
    out.sort();
    out
}

#[test]
fn rust_and_cpp_capture_equal_symbols_and_edges() {
    let (rust_fragments, rust_harvested) = harvest("rust", RUST_FIXTURE);
    let (cpp_fragments, cpp_harvested) = harvest("cpp", CPP_FIXTURE);
    let rust = projection(&rust_fragments, &rust_harvested);
    let cpp = projection(&cpp_fragments, &cpp_harvested);
    assert_eq!(
        rust, cpp,
        "extraction parity gap: rust {rust:?} vs cpp {cpp:?}"
    );
    // The parallel core, spelled out: free function, struct, scoped
    // method, and the method→function call edge on both sides.
    for (name, kind, scope, calls) in &rust {
        match name.as_str() {
            "parity_add" => {
                assert_eq!(kind, "Function");
                assert!(scope.is_empty());
                assert!(calls.is_empty());
            }
            "ParityCounter" => {
                assert_eq!(kind, "Class");
                assert!(scope.is_empty());
            }
            "bump" => {
                assert_eq!(kind, "Function");
                assert_eq!(scope, "ParityCounter");
                assert_eq!(calls, &vec!["parity_add".to_string()]);
            }
            other => panic!("unexpected symbol in parallel core: {other}"),
        }
    }
}

#[test]
fn call_edges_resolve_bump_to_parity_add_in_both_languages() {
    // Edge capture end to end: harvest rows feed the graph assembly,
    // and the caller→callee edge must survive in both languages.
    for (format, text, file) in [
        ("rust", RUST_FIXTURE, "parity.rs"),
        ("cpp", CPP_FIXTURE, "parity.cpp"),
    ] {
        let (_, harvested) = harvest(format, text);
        let symbols: Vec<(String, String, Vec<String>)> = harvested
            .symbols
            .iter()
            .filter_map(|symbol| {
                symbol
                    .name
                    .clone()
                    .map(|name| (name, file.to_string(), symbol.calls.clone()))
            })
            .collect();
        let index = crate::graph_index::GraphIndex::build_from_rows(
            &[file.to_string()],
            &[],
            &symbols,
            &[".".to_string()],
        )
        .expect("graph builds");
        assert!(
            index
                .call_edges()
                .iter()
                .any(|edge| edge.caller_symbol.as_deref() == Some("bump")
                    && edge.callee == "parity_add"),
            "{format} graph lacks bump→parity_add: {:?}",
            index.call_edges()
        );
    }
}

/// Filed gap G1: constructors are captured under language-native
/// names (Rust `new`, C++ self-named) with the same scoped-Function
/// shape. The cross-language canonical-key work owns mapping them;
/// this test pins the shape so that mapping lands deliberately.
#[test]
fn constructors_captured_with_language_native_names() {
    let rust = r"pub struct CtorProbe {
    pub value: i32,
}

impl CtorProbe {
    pub fn new() -> Self {
        Self { value: 0 }
    }
}
";
    let cpp = r"struct CtorProbe {
    int value;
    CtorProbe() : value(0) {}
};
";
    let (_, rust_harvested) = harvest("rust", rust);
    let (_, cpp_harvested) = harvest("cpp", cpp);
    let rust_new = rust_harvested
        .symbols
        .iter()
        .find(|symbol| symbol.name.as_deref() == Some("new"))
        .expect("rust captures new");
    assert_eq!(rust_new.scope, vec!["CtorProbe".to_string()]);
    let cpp_ctor = cpp_harvested
        .symbols
        .iter()
        .find(|symbol| symbol.name.as_deref() == Some("CtorProbe") && !symbol.scope.is_empty())
        .expect("cpp captures the constructor");
    assert_eq!(cpp_ctor.scope, vec!["CtorProbe".to_string()]);
}
