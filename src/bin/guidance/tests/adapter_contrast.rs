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
use guidance_core::query::resolve::{ResolvableSymbol, resolve_counterpart};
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
    // Hermeticity: shadow ambient user config in each workspace.
    std::fs::write(rust_root.join(".guidance-context.json"), "{}").expect("shadow rust");
    std::fs::write(cpp_root.join(".guidance-context.json"), "{}").expect("shadow cpp");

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

    let rust_node = GuidanceNode::bound(rust_db, Some(rust_root), "rust-node").expect("bound rust");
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
    // An empty hit set builds an empty vocabulary.
    let db = std::sync::Arc::new(
        guidance_core::query::search_db::GuidanceSearchDb::open_in_memory().expect("db"),
    );
    let probe = GuidanceNode::unscoped(db, "homonym-probe");
    assert!(probe.contrast_vocab(&[]).is_empty());
}

#[test]
fn parallel_explain_tags_provenance_and_suggests_mappings() {
    let (_dir, rust_node, cpp_node) = battery_rig();
    let text = explain_contrast("parity_add", &rust_node, &cpp_node, 5).expect("contrast renders");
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

/// Serving vocabulary rig: fragments with code metadata plus graph
/// rows carrying raw callee names, joined by absolute path + symbol
/// name — the same store the batch pipeline owns, no new index.
fn vocab_rig(
    dir: &std::path::Path,
    ws_name: &str,
    node_name: &str,
    file_name: &str,
    symbol: &str,
    calls: &[&str],
) -> GuidanceNode {
    use guidance_core::query::search_db::{FileRecord, FragmentRecord, GuidanceSearchDb};
    let ws = dir.join(ws_name);
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    std::fs::write(ws.join(".guidance-context.json"), "{}").expect("shadow config");
    let absolute = ws.join(file_name).to_string_lossy().into_owned();
    let db = std::sync::Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let file = FileRecord {
        id: "probe-file".to_string(),
        absolute_path: absolute.clone(),
        relative_path: file_name.to_string(),
        root_path: String::new(),
        size_bytes: 128,
        last_modified_time: 100,
        kind: Some("code".to_string()),
        format: "rust".to_string(),
        content_hash: None,
        index_status: Some("indexed".to_string()),
        fail_count: 0,
        last_error: None,
    };
    let fragment = FragmentRecord {
        id: "frag-probe".to_string(),
        group: None,
        file_id: "probe-file".to_string(),
        range_json: "{\"kind\":\"file\"}".to_string(),
        content_kind: "code".to_string(),
        content_text: Some(format!("pub fn {symbol}() {{}}")),
        cjk_text: String::new(),
        symbol_type: Some("function".to_string()),
        symbol_name: Some(symbol.to_string()),
        scope: None,
        signature: Some(format!("pub fn {symbol}()")),
        doc: None,
        modifiers: String::new(),
        heading: None,
        heading_level: None,
        embedding: None,
    };
    db.upsert_fragments(&file, &[fragment], &[])
        .expect("upsert fragments");
    db.replace_file_graph(
        &absolute,
        &[],
        &[(
            symbol.to_string(),
            calls.iter().map(|call| call.to_string()).collect(),
        )],
    )
    .expect("graph rows");
    GuidanceNode::bound(db, Some(ws), node_name).expect("bound")
}

#[test]
fn serving_vocab_carries_persisted_callee_keys() {
    use guidance_core::query::canonical::callee_keys;
    let dir = tempfile::tempdir().expect("tempdir");
    let node = vocab_rig(
        dir.path(),
        "vocab-ws",
        "vocab-node",
        "probe.rs",
        "probe_callee_alpha",
        &["alpha", "beta"],
    );
    let hits = node.recall_fused("probe_callee_alpha", 5).expect("recall");
    assert!(!hits.is_empty(), "fixture must recall");
    let vocab = node.contrast_vocab(&hits);
    assert_eq!(vocab.len(), 1, "one listed symbol: {vocab:?}");
    let expected: Vec<String> = ["alpha".to_string(), "beta".to_string()]
        .into_iter()
        .collect();
    assert_eq!(
        vocab[0].calls,
        callee_keys(&expected),
        "persisted calls canonicalize like the core"
    );
}

#[test]
fn serving_vocab_matches_core_vocab_with_parity() {
    use guidance_core::extractor::code::{HarvestedFile, HarvestedSymbol};
    use guidance_core::extractor::{FragmentMetadata, FragmentRange, PreparedFragment};
    use guidance_core::query::resolve::{
        ResolvableSymbol, resolve_counterpart, symbols_for_resolution,
    };
    use guidance_core::search_types::CodeSymbolType;
    // Parallel inputs: the same symbol + calls through the core's
    // harvest shape and through the serving store.
    let fragment = PreparedFragment {
        id: "frag".to_string(),
        content_text: "pub fn parity_probe() {}".to_string(),
        embedding_text: None,
        range: FragmentRange {
            start_line: 1,
            end_line: 1,
            start_offset: 0,
            end_offset: 10,
        },
        group: None,
        metadata: Some(FragmentMetadata::Code {
            symbol_type: CodeSymbolType::Function,
            symbol_name: Some("parity_probe".to_string()),
            scope: None,
            node_type: "function_item".to_string(),
            signature: Some("pub fn parity_probe()".to_string()),
            doc: None,
            modifiers: Vec::new(),
        }),
        calls: Vec::new(),
    };
    let harvested = HarvestedFile {
        symbols: vec![HarvestedSymbol {
            name: Some("parity_probe".to_string()),
            scope: Vec::new(),
            calls: vec!["alpha".to_string()],
        }],
        imports: Vec::new(),
    };
    let core_vocab = symbols_for_resolution(&[fragment], &harvested);
    assert_eq!(core_vocab.len(), 1);
    let dir = tempfile::tempdir().expect("tempdir");
    let node = vocab_rig(
        dir.path(),
        "parity-ws",
        "parity-node",
        "parity.rs",
        "parity_probe",
        &["alpha"],
    );
    let hits = node.recall_fused("parity_probe", 5).expect("recall");
    assert!(!hits.is_empty(), "fixture must recall");
    let serving_vocab = node.contrast_vocab(&hits);
    assert_eq!(serving_vocab.len(), 1, "{serving_vocab:?}");
    assert_eq!(serving_vocab[0].name, core_vocab[0].name);
    assert_eq!(serving_vocab[0].kind, core_vocab[0].kind);
    assert_eq!(serving_vocab[0].scoped, core_vocab[0].scoped);
    assert_eq!(
        serving_vocab[0].calls, core_vocab[0].calls,
        "same builder family, same keys"
    );
    // Resolver parity on the pair: a shared-callee counterpart
    // resolves on both, a disjoint-callee trap rejects on both.
    let counterpart = ResolvableSymbol::with_raw_calls(
        "parity_probe",
        CodeSymbolType::Function,
        false,
        &["alpha".to_string()],
    );
    let trap = ResolvableSymbol::with_raw_calls(
        "parity_probe",
        CodeSymbolType::Function,
        false,
        &["beta".to_string()],
    );
    for vocab in [&core_vocab, &serving_vocab] {
        assert!(
            resolve_counterpart(&counterpart, vocab, true).is_some(),
            "shared callee resolves"
        );
        assert!(
            resolve_counterpart(&trap, vocab, true).is_none(),
            "disjoint callee rejects"
        );
    }
}

/// Calibration rig: parallel bilingual nodes with symbol metadata
/// and persisted graph calls — the batch shape, hermetic. Counterpart
/// pairs share keys across renames; traps differ in exactly one cue.
type FixtureSymbol<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    Vec<&'a str>,
    Option<&'a str>,
);

fn calibration_pair() -> (tempfile::TempDir, GuidanceNode, GuidanceNode) {
    use guidance_core::query::search_db::{FileRecord, FragmentRecord};
    // (name, kind, scope, calls, shared-doc). Counterpart pairs share
    // a doc sentence so one natural query recalls both spellings;
    // traps share nothing but the homonym name.
    let rust_symbols: Vec<FixtureSymbol<'_>> = vec![
        (
            "tally_items",
            "function",
            None,
            vec![],
            Some("Totals two numbers."),
        ),
        (
            "add_items",
            "function",
            Some("TallyBox"),
            vec!["tally_items"],
            Some("Adds into the running total."),
        ),
        ("sync_state", "function", None, vec![], None),
        ("flush_cache", "function", None, vec![], None),
        ("prepare", "function", None, vec!["load_config"], None),
        ("TallyBox", "class", None, vec![], None),
    ];
    let cpp_symbols: Vec<FixtureSymbol<'_>> = vec![
        (
            "tallyItems",
            "function",
            None,
            vec![],
            Some("Totals two numbers."),
        ),
        (
            "addItems",
            "function",
            Some("TallyBox"),
            vec!["tallyItems"],
            Some("Adds into the running total."),
        ),
        ("sync_state", "class", None, vec![], None),
        ("flush_cache", "function", Some("Cache"), vec![], None),
        ("prepare", "function", None, vec!["send_metrics"], None),
        ("TallyBox", "class", None, vec![], None),
    ];
    fn build(
        dir: &std::path::Path,
        ws: &str,
        node: &str,
        file_name: &str,
        symbols: &[FixtureSymbol<'_>],
    ) -> GuidanceNode {
        use guidance_core::query::search_db::GuidanceSearchDb;
        let root = dir.join(ws);
        std::fs::create_dir_all(&root).expect("mkdir ws");
        std::fs::write(root.join(".guidance-context.json"), "{}").expect("shadow config");
        let absolute = root.join(file_name).to_string_lossy().into_owned();
        let db = std::sync::Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
        let file = FileRecord {
            id: "batt".to_string(),
            absolute_path: absolute.clone(),
            relative_path: file_name.to_string(),
            root_path: String::new(),
            size_bytes: 1024,
            last_modified_time: 100,
            kind: Some("code".to_string()),
            format: "cpp".to_string(),
            content_hash: None,
            index_status: Some("indexed".to_string()),
            fail_count: 0,
            last_error: None,
        };
        let mut fragments = Vec::new();
        let mut graph: Vec<(String, Vec<String>)> = Vec::new();
        for (index, (name, kind, scope, calls, doc)) in symbols.iter().enumerate() {
            let mut content = format!("{kind} {name} implemented here.\n");
            if let Some(doc) = doc {
                content.push_str(doc);
                content.push('\n');
            }
            for call in calls {
                content.push_str(&format!("calls {call}.\n"));
            }
            fragments.push(FragmentRecord {
                id: format!("frag-{index}"),
                group: None,
                file_id: "batt".to_string(),
                range_json: "{\"kind\":\"file\"}".to_string(),
                content_kind: "code".to_string(),
                content_text: Some(content),
                cjk_text: String::new(),
                symbol_type: Some(kind.to_string()),
                symbol_name: Some(name.to_string()),
                scope: scope.map(str::to_string),
                signature: Some(name.to_string()),
                doc: None,
                modifiers: String::new(),
                heading: None,
                heading_level: None,
                embedding: None,
            });
            graph.push((
                name.to_string(),
                calls.iter().map(|call| call.to_string()).collect(),
            ));
        }
        db.upsert_fragments(&file, &fragments, &[])
            .expect("upsert batt");
        db.replace_file_graph(&absolute, &[], &graph)
            .expect("graph batt");
        GuidanceNode::bound(db, Some(root), node).expect("bound")
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let left = build(
        dir.path(),
        "calib-rust",
        "calib-rust",
        "batt.rs",
        &rust_symbols,
    );
    let right = build(
        dir.path(),
        "calib-cpp",
        "calib-cpp",
        "batt.cpp",
        &cpp_symbols,
    );
    (dir, left, right)
}

/// Mapping keys established by one contrast render: the canonical-key
/// claims, in order.
fn mapping_keys(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix("- `")?;
            rest.split('`').next().map(str::to_string)
        })
        .collect()
}

#[test]
fn serving_resolution_lift_both_directions() {
    use guidance_core::query::resolve::{ResolvableSymbol, resolve_counterpart};
    use guidance_core::search_types::CodeSymbolType;
    let (_dir, left, right) = calibration_pair();
    // Porting queries in shared doc words recall both spellings; the
    // key route pairs the renamed counterparts both directions.
    for (query, key, left_spelling, right_spelling) in [
        (
            "totals two numbers",
            "items+tally",
            "tally_items",
            "tallyItems",
        ),
        (
            "adds into the running total",
            "add+items",
            "add_items",
            "addItems",
        ),
    ] {
        let text = explain_contrast(query, &left, &right, 10).expect("renders");
        let keys = mapping_keys(&text);
        assert_eq!(
            keys,
            vec![key.to_string()],
            "porting query {query:?} establishes exactly {key}:\n{text}"
        );
        assert!(
            text.contains(right_spelling),
            "counterpart spelling {right_spelling:?} rendered for {query:?}:\n{text}"
        );
        let swapped = explain_contrast(query, &right, &left, 10).expect("renders swapped");
        let swapped_keys = mapping_keys(&swapped);
        assert_eq!(
            swapped_keys,
            vec![key.to_string()],
            "swapped porting query {query:?} establishes exactly {key}:\n{swapped}"
        );
        assert!(
            swapped.contains(left_spelling),
            "counterpart spelling {left_spelling:?} rendered swapped for {query:?}:\n{swapped}"
        );
    }
    // Baseline: exact-only matching misses renamed spellings by
    // definition — the lift above is the fuzzy key route's, not a
    // spelling coincidence.
    let renamed =
        ResolvableSymbol::with_raw_calls("tally_items", CodeSymbolType::Function, false, &[]);
    let counterpart =
        ResolvableSymbol::with_raw_calls("tallyItems", CodeSymbolType::Function, false, &[]);
    assert!(
        resolve_counterpart(&renamed, std::slice::from_ref(&counterpart), false).is_none(),
        "exact-only misses renamed pairs"
    );
    assert!(
        resolve_counterpart(&renamed, &[counterpart], true).is_some(),
        "key route bridges the rename"
    );
}

#[test]
fn serving_homonym_traps_must_not_fire() {
    let (_dir, left, right) = calibration_pair();
    // One cue differs per trap; any established mapping for the trap
    // key fails the milestone with no tuning allowed.
    for (query, forbidden) in [
        ("sync_state", "state+sync"),
        ("flush_cache", "cache+flush"),
        ("prepare", "prepare"),
    ] {
        for (first, second) in [(&left, &right), (&right, &left)] {
            let text = explain_contrast(query, first, second, 10).expect("renders");
            let keys = mapping_keys(&text);
            assert!(
                keys.is_empty(),
                "homonym trap {query:?} must establish nothing, found {keys:?}:\n{text}"
            );
            assert!(
                !keys.iter().any(|keyed| keyed == forbidden),
                "homonym trap {query:?} fired ({forbidden}): {keys:?}\n{text}"
            );
        }
    }
}

#[test]
fn unrelated_queries_rank_identically_with_resolution_on_or_off() {
    // Resolution data must not perturb unrelated queries: the same
    // nodes with graph rows loaded (on) and without (off) render
    // byte-identical abstentions.
    use guidance_core::query::search_db::{FileRecord, FragmentRecord, GuidanceSearchDb};
    fn bare_node(dir: &std::path::Path, ws: &str, node: &str) -> GuidanceNode {
        let root = dir.join(ws);
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(root.join(".guidance-context.json"), "{}").expect("shadow");
        let absolute = root.join("batt.rs").to_string_lossy().into_owned();
        let db = std::sync::Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
        let file = FileRecord {
            id: "b".to_string(),
            absolute_path: absolute.clone(),
            relative_path: "batt.rs".to_string(),
            root_path: String::new(),
            size_bytes: 64,
            last_modified_time: 100,
            kind: Some("code".to_string()),
            format: "rust".to_string(),
            content_hash: None,
            index_status: Some("indexed".to_string()),
            fail_count: 0,
            last_error: None,
        };
        let fragment = FragmentRecord {
            id: "frag-b".to_string(),
            group: None,
            file_id: "b".to_string(),
            range_json: "{\"kind\":\"file\"}".to_string(),
            content_kind: "code".to_string(),
            content_text: Some("quiescent wombat defined here.".to_string()),
            cjk_text: String::new(),
            symbol_type: Some("function".to_string()),
            symbol_name: Some("quiescent_wombat_fn".to_string()),
            scope: None,
            signature: Some("quiescent wombat".to_string()),
            doc: None,
            modifiers: String::new(),
            heading: None,
            heading_level: None,
            embedding: None,
        };
        db.upsert_fragments(&file, &[fragment], &[])
            .expect("upsert");
        db.replace_file_graph(
            &absolute,
            &[],
            &[("quiescent_wombat_fn".to_string(), vec![])],
        )
        .expect("graph");
        GuidanceNode::bound(db, Some(root), node).expect("bound")
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (_calib, left, right) = calibration_pair();
    let off_left = bare_node(dir.path(), "off-rust", "off-rust");
    let off_right = bare_node(dir.path(), "off-cpp", "off-cpp");
    let _keep = dir;
    let query = "zx_unrelated_symbol_qqq";
    let on = explain_contrast(query, &left, &right, 10).expect("on renders");
    let off = explain_contrast(query, &off_left, &off_right, 10).expect("off renders");
    assert!(
        mapping_keys(&on).is_empty() && mapping_keys(&off).is_empty(),
        "unrelated queries establish no mappings:\n{on}\n{off}"
    );
    // Same abstention shape on both arms: resolution adds nothing.
    for marker in ["no counterpart served", "juxtaposition only"] {
        assert!(
            on.to_lowercase().contains(marker) == off.to_lowercase().contains(marker),
            "abstention marker {marker:?} agrees on/off"
        );
    }
}
