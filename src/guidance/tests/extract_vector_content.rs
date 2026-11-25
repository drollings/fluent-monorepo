//! P2 `vector_content` tests: metadata prefix lines, 25% budget,
//! truncation markers, char-boundary safety.

use super::*;
use crate::extractor::FragmentMetadata;
use crate::search_types::CodeSymbolType;
use common_core::string::{truncate_utf16_units, utf16_len};

fn code_meta() -> FragmentMetadata {
    FragmentMetadata::Code {
        symbol_type: CodeSymbolType::Function,
        symbol_name: Some("add".to_string()),
        scope: None,
        node_type: "function_declaration".to_string(),
        signature: Some("async function add(value: number): Promise<number>".to_string()),
        doc: Some("Adds one.".to_string()),
        modifiers: vec!["async".to_string()],
    }
}

#[test]
fn metadata_prefix_joins_code_lines() {
    let text = vector_content_for_fragment(&Some(code_meta()), "body", None);
    assert!(text.starts_with("symbol: function add\n"), "{text:?}");
    assert!(
        text.contains("signature: async function add(value: number): Promise<number>\n"),
        "{text:?}"
    );
    assert!(text.contains("modifiers: async\n"), "{text:?}");
    assert!(text.contains("doc: Adds one.\n"), "{text:?}");
    assert!(text.ends_with("\nbody"), "{text:?}");
}

#[test]
fn metadata_budget_caps_prefix_at_quarter_chunk() {
    let (max, overlap) = chunk_options_for_metadata(100, 10, &Some(code_meta()));
    assert!(max < 100, "{max}");
    assert!(overlap <= 10, "{overlap}");
    let text = vector_content_for_fragment(&Some(code_meta()), "body", Some(100));
    let prefix = text.strip_suffix("\nbody").expect("suffix");
    assert!(utf16_len(prefix) <= 25, "{prefix:?}");
}

#[test]
fn no_metadata_returns_content_unchanged() {
    assert_eq!(
        vector_content_for_fragment(&None, "body", Some(100)),
        "body"
    );
}

#[test]
fn truncate_utf16_units_marks_truncation() {
    assert_eq!(truncate_utf16_units("hello world", 8), "hello...");
    assert_eq!(truncate_utf16_units("hi", 10), "hi");
    assert_eq!(truncate_utf16_units("hello", 3), "...");
    assert_eq!(truncate_utf16_units("hello", 2), "..");
}

#[test]
fn truncation_never_splits_characters() {
    let emoji = "😀".repeat(80);
    let cut = truncate_utf16_units(&emoji, 100);
    assert!(cut.ends_with("..."), "{cut:?}");
    assert!(cut.is_char_boundary(cut.len() - 3), "char boundary");
    // The payload is whole emoji snapped back under budget + marker.
    assert_eq!(cut.chars().count(), 48 + 3);
}

#[test]
fn markdown_metadata_uses_heading_lines() {
    let meta = Some(FragmentMetadata::Markdown {
        heading: Some("Guide".to_string()),
        level: Some(2),
        scope: Some("Top".to_string()),
    });
    let text = vector_content_for_fragment(&meta, "body", None);
    assert!(
        text.starts_with("heading: Guide\nheading_level: 2\nscope: Top\n"),
        "{text:?}"
    );
}

/// M1.4: `one_line` migrated to
/// `common_core::string::collapse_whitespace` (C2). Expected outputs
/// below were verified byte-identical against the removed `one_line`
/// before migration; they now pin the shared primitive at this call
/// site.
#[test]
fn one_line_matches_shared_collapse() {
    let cases = [
        ("a  b", "a b"),
        ("\ttab\nnewline  mix ", "tab newline mix"),
        ("", ""),
        ("   ", ""),
        ("a b c", "a b c"),
        ("line1\nline2", "line1 line2"),
        ("a b", "a b"),
        ("h\u{e9}llo  w\u{f6}rld", "h\u{e9}llo w\u{f6}rld"),
        ("x", "x"),
        ("  padded  ", "padded"),
    ];
    for (input, want) in cases {
        assert_eq!(
            common_core::string::collapse_whitespace(input),
            want,
            "input={input:?}"
        );
    }
}

#[test]
fn search_terms_home_matches_vector_content_bytes() {
    let meta = Some(code_meta());
    let via_home = search_terms_for_fragment(&meta, "body", None);
    let via_content = vector_content_for_fragment(&meta, "body", None);
    assert_eq!(via_home, via_content);
    assert!(
        via_home.starts_with("symbol: function add\n"),
        "{via_home:?}"
    );
}
