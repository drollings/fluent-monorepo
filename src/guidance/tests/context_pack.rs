//! Pack budget compliance, determinism, and drop accounting.

use super::{pack_context, ContextItem, DEFAULT_PACK_TOKENS};

fn item(source: &str, text: &str) -> ContextItem {
    ContextItem {
        text: text.to_string(),
        source: source.to_string(),
    }
}

#[test]
fn small_packs_keep_everything_in_priority_order() {
    let items = vec![item("a", "alpha"), item("b", "beta"), item("c", "gamma")];
    let pack = pack_context(&items, DEFAULT_PACK_TOKENS);
    assert_eq!(pack.items, items);
    assert_eq!(pack.dropped, 0);
}

#[test]
fn budget_bounds_total_estimate() {
    let big: String = "x ".repeat(10_000);
    let items = vec![item("a", &big), item("b", "tiny")];
    let pack = pack_context(&items, 100);
    let total: u64 = pack
        .items
        .iter()
        .map(|item| fluent_llm::tokens::estimate_tokens(&item.text))
        .sum();
    assert!(total <= 100, "total {total} exceeds budget");
    assert!(pack.dropped >= 1);
    assert_eq!(pack.items.len() + pack.dropped, items.len());
}

#[test]
fn packs_are_deterministic() {
    let items = vec![item("a", "alpha text here"), item("b", "beta text here")];
    assert_eq!(pack_context(&items, 50), pack_context(&items, 50));
}

#[test]
fn zero_budget_drops_everything() {
    let items = vec![item("a", "alpha")];
    let pack = pack_context(&items, 0);
    assert!(pack.items.is_empty(), "expected empty");
    assert_eq!(pack.dropped, 1);
}

#[test]
fn pack_manifest_carries_handle_slices_and_stays_backward_compatible() {
    use super::{build_task_pack, pack_slice, PackInput, PACK_HANDLE_KIND};
    // Manifest handles align with citations; slices address kept
    // items exactly; old manifests without `handles` still parse.
    let input = PackInput {
        target_source: "pub fn alpha() {}\nline two\nline three".to_string(),
        target_path: "src/a.rs".to_string(),
        diagnostic: None,
        callee_sigs: vec![],
        callers: vec![],
        siblings: vec![],
        test_excerpts: vec![],
        budget_tokens: 10_000,
    };
    let (pack, manifest) = build_task_pack(&input);
    assert!(!pack.items.is_empty());
    assert_eq!(manifest.citations.len(), pack.items.len());
    assert_eq!(manifest.handles.len(), pack.items.len());
    let first = &pack.items[0];
    let handle = crate::handles::handle_id(PACK_HANDLE_KIND, first.text.as_bytes());
    assert!(manifest.handles.contains(&handle));
    assert_eq!(
        pack_slice(&pack, &handle, 1, 2),
        Some(crate::handles::slice_lines(&first.text, 1, 2))
    );
    assert_eq!(pack_slice(&pack, "h:deadbeef", 1, 2), None);
    let legacy = serde_json::json!({
        "citations": ["src/a.rs"],
        "hashes": ["abc"],
        "tiers": ["exact"],
        "suspicious": false,
    });
    let back: super::PackManifest = serde_json::from_value(legacy).expect("legacy parses");
    assert!(back.handles.is_empty(), "absent field defaults empty");
}

#[test]
fn pack_digest_is_deterministic_over_slices() {
    // Digest-over-slice composes deterministically: same pack and
    // window always render the same digest line.
    use super::PACK_HANDLE_KIND;
    let items = vec![
        item("a", "alpha\nbeta\ngamma\ndelta"),
        item("b", "one\ntwo"),
    ];
    let pack = pack_context(&items, DEFAULT_PACK_TOKENS);
    let handle =
        crate::handles::handle_id(PACK_HANDLE_KIND, "alpha\nbeta\ngamma\ndelta".as_bytes());
    let slice = super::pack_slice(&pack, &handle, 2, 3).expect("slice");
    assert_eq!(slice, "beta\ngamma");
    let first = crate::handles::digest("pack", &slice);
    let second = crate::handles::digest(
        "pack",
        &super::pack_slice(&pack, &handle, 2, 3).expect("slice"),
    );
    assert_eq!(first, second);
    assert!(first.starts_with("pack (2 lines)\n"));
}
