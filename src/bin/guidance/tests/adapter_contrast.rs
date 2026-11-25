//! Bilingual battery: parallel Rust/C++ implementations with
//! known-good cross-language answers plus homonym negatives.
//!
//! Included via `#[path]` forwarder in `adapter.rs`. The battery
//! adjudicates the cross-language gate: canonical mapping must pair
//! true counterparts (incl. convention drift and G1 constructors)
//! and must propose nothing for homonyms; contrast rendering must
//! tag every row with provenance and abstain explicitly on empty
//! sides. No synthesis anywhere — juxtaposition only.

use super::*;
use guidance_core::query::canonical::concept_key;
use guidance_core::query::resolve::{resolve_counterpart, ResolvableSymbol};
use guidance_core::search_types::CodeSymbolType;

fn free_fn(name: &str) -> ResolvableSymbol {
    ResolvableSymbol {
        name: name.to_string(),
        kind: CodeSymbolType::Function,
        scoped: false,
        calls: std::collections::BTreeSet::new(),
    }
}

fn method(name: &str) -> ResolvableSymbol {
    ResolvableSymbol {
        name: name.to_string(),
        kind: CodeSymbolType::Function,
        scoped: true,
        calls: std::collections::BTreeSet::new(),
    }
}

const RUST_BATTERY: &str = r#"/// Adds two numbers.
pub fn parity_add(a: i32, b: i32) -> i32 {
    a + b
}

/// Rust-only helper.
pub fn rust_only_fn() -> i32 {
    41
}

pub struct CtorProbe {
    pub value: i32,
}

impl CtorProbe {
    pub fn new() -> Self {
        Self { value: 0 }
    }
}
"#;

const CPP_BATTERY: &str = r#"/// Adds two numbers.
int parity_add(int a, int b) {
    return a + b;
}

/// C++-only helper.
int cpp_only_fn() {
    return 42;
}

struct CtorProbe {
    int value;
    CtorProbe() : value(0) {}
};
"#;

/// Bilingual rig: same behavior, two languages, own DBs and roots.
fn battery_rig() -> (tempfile::TempDir, GuidanceNode, GuidanceNode) {
    use guidance_core::query::ingest::ingest_text_file;
    use guidance_core::query::search_db::GuidanceSearchDb;
    use guidance_core::search_types::FileInfo;
    use std::sync::Arc;

    fn file_info(absolute: &std::path::Path, relative: &str, format: &str) -> FileInfo {
        FileInfo {
            id: relative.to_string(),
            absolute_path: absolute.to_string_lossy().into_owned(),
            relative_path: relative.to_string(),
            root_path: String::new(),
            size_bytes: 128,
            last_modified_time: 100,
            content_hash: None,
            kind: Some(guidance_core::search_types::FileKind::Code),
            format: format.to_string(),
            index_status: None,
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let rust_root = dir.path().join("rust-ws");
    let cpp_root = dir.path().join("cpp-ws");
    std::fs::create_dir_all(&rust_root).expect("mkdir rust");
    std::fs::create_dir_all(&cpp_root).expect("mkdir cpp");

    let rust_file = rust_root.join("parity.rs");
    std::fs::write(&rust_file, RUST_BATTERY).expect("write rust");
    let rust_db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    ingest_text_file(
        rust_db.as_ref(),
        &file_info(&rust_file, "parity.rs", "rust"),
        RUST_BATTERY,
        None,
        None,
    )
    .expect("ingest rust");

    let cpp_file = cpp_root.join("parity.cpp");
    std::fs::write(&cpp_file, CPP_BATTERY).expect("write cpp");
    let cpp_db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    ingest_text_file(
        cpp_db.as_ref(),
        &file_info(&cpp_file, "parity.cpp", "cpp"),
        CPP_BATTERY,
        None,
        None,
    )
    .expect("ingest cpp");

    let rust_node =
        GuidanceNode::bound(rust_db, Some(rust_root), "rust-node").expect("bound rust");
    let cpp_node = GuidanceNode::bound(cpp_db, Some(cpp_root), "cpp-node")
        .expect("bound cpp")
        .with_languages(vec!["cpp".to_string()]);
    (dir, rust_node, cpp_node)
}

#[test]
fn shared_symbols_resolve_across_languages() {
    // Spelling conventions collapse to one key: snake, camel, and
    // shout spell the same domain action.
    assert_eq!(concept_key("parity_add"), concept_key("parityAdd"));
    assert_ne!("parity_add", "parityAdd");
    // The one resolver pairs them (fuzzy arm authorized by the
    // bilingual lift gate); scoped methods pair in shared scopes.
    let hit = resolve_counterpart(&free_fn("parity_add"), &[free_fn("parityAdd")], true)
        .expect("convention-drift counterpart resolves");
    assert_eq!(hit.name, "parityAdd");
    let hit = resolve_counterpart(&method("bump"), &[method("bump")], true)
        .expect("shared-scope method resolves");
    assert_eq!(hit.name, "bump");
}

#[test]
fn constructors_stay_unmapped_by_design_g1_verdict() {
    // Gap G1 adjudicated: Rust `new` keys `new`, the C++ self-named
    // ctor keys `ctor+probe` — different domain-action keys by
    // design (`new` is a language convention, not a portable action).
    // Both spellings still render in contrast juxtaposition; no
    // equivalence is claimed. A future constructor porting battery
    // reopens this verdict with goldens, never with a rule tweak.
    assert_ne!(concept_key("new"), concept_key("CtorProbe"));
    assert!(resolve_counterpart(&method("new"), &[method("CtorProbe")], true).is_none());
}

#[test]
fn homonym_traps_propose_no_mapping() {
    // Same key, different kind: a `sync_state` function is never a
    // `sync_state` struct, whatever the spelling.
    let func = free_fn("sync_state");
    let strukt = ResolvableSymbol {
        kind: CodeSymbolType::Class,
        ..free_fn("sync_state")
    };
    assert!(resolve_counterpart(&func, &[strukt], true).is_none());
    // Same key and kind, different scope shape: free vs method.
    assert!(resolve_counterpart(&free_fn("flush_cache"), &[method("flush_cache")], true).is_none());
    assert!(resolve_counterpart(&method("flush_cache"), &[free_fn("flush_cache")], true).is_none());
    // Single-side symbols never pair: no counterpart, no mapping.
    assert!(contrast_vocab_of(&[]).is_empty());
}

#[test]
fn parallel_explain_tags_provenance_and_suggests_mappings() {
    let (_dir, rust_node, cpp_node) = battery_rig();
    let text =
        explain_contrast("parity_add", &rust_node, &cpp_node, 5).expect("contrast renders");
    // Provenance on every row: agents tell sources apart.
    assert!(text.contains("[rust-node]"), "{text}");
    assert!(text.contains("[cpp-node]"), "{text}");
    // The shared symbol is suggested as a mapping, not invented prose.
    assert!(text.contains("parity_add"), "{text}");
    // No confabulated comparison prose: juxtaposition only.
    assert!(!text.to_lowercase().contains("better"), "{text}");
    assert!(!text.to_lowercase().contains("prefer"), "{text}");
}

#[test]
fn contrast_abstains_explicitly_on_empty_sides() {
    let (_dir, rust_node, cpp_node) = battery_rig();
    let text = explain_contrast("rust_only_fn", &rust_node, &cpp_node, 5).expect("renders");
    assert!(text.contains("[rust-node]"), "{text}");
    // The C++ side has no counterpart: named abstention, never silence.
    assert!(
        text.contains("no counterpart served"),
        "empty side must abstain explicitly: {text}"
    );
}

#[test]
fn contrast_is_deterministic_for_porting_queries() {
    let (_dir, rust_node, cpp_node) = battery_rig();
    let first = explain_contrast("parity_add", &rust_node, &cpp_node, 5).expect("first");
    let second = explain_contrast("parity_add", &rust_node, &cpp_node, 5).expect("second");
    assert_eq!(first, second);
}
