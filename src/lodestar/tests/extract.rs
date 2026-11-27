//! Grammar-audit tests: per-language fixtures with pinned symbols,
//! calls, and node-kind behavior, plus the third-language seam test.
//! Included via `#[path]` forwarder, per repo convention. Hermetic:
//! fixture files, no network, no model.

use super::extract::{CodeSymbol, Language, LanguagePlugin, SymbolKind, plugins};
use std::sync::Arc;

fn fixture(lang: &str, name: &str) -> (String, String) {
    let path = format!("tests/fixtures/{lang}/{name}");
    let text = std::fs::read_to_string(&path).expect("fixture");
    (path, text)
}

fn plugin_for(id: &str) -> Arc<dyn Language> {
    plugins()
        .into_iter()
        .find(|plugin| plugin.id() == id)
        .expect("language registered")
}

#[test]
fn registry_covers_rust_and_python_by_extension() {
    let by_ext: Vec<(&str, &str)> = plugins()
        .iter()
        .flat_map(|plugin| {
            plugin
                .extensions()
                .iter()
                .map(move |ext| (*ext, plugin.id()))
        })
        .collect();
    assert!(by_ext.contains(&("rs", "rust")));
    assert!(by_ext.contains(&("py", "python")));
    assert!(plugin_for("rust").extensions().contains(&"rs"));
}

#[test]
fn rust_symbols_match_the_fixture() {
    let (path, text) = fixture("rust", "sample.rs");
    let plugin = plugin_for("rust");
    let (mut symbols, _) = plugin.parse(&path, &text).expect("parse");
    symbols.sort_by_key(|a| a.start_line);
    let names: Vec<(&str, SymbolKind, u32, u32)> = symbols
        .iter()
        .map(|symbol| {
            (
                symbol.name.as_str(),
                symbol.kind,
                symbol.start_line,
                symbol.end_line,
            )
        })
        .collect();
    assert_eq!(
        names,
        vec![
            ("add", SymbolKind::Function, 2, 4),
            ("Counter", SymbolKind::Class, 6, 8),
            ("bump", SymbolKind::Method, 12, 15),
            ("helper", SymbolKind::Function, 18, 20),
        ]
    );
}

#[test]
fn rust_calls_name_callees_with_lines() {
    let (path, text) = fixture("rust", "sample.rs");
    let plugin = plugin_for("rust");
    let (_, mut calls) = plugin.parse(&path, &text).expect("parse");
    calls.sort_by_key(|call| call.line);
    let names: Vec<(&str, u32)> = calls
        .iter()
        .map(|call| (call.name.as_str(), call.line))
        .collect();
    assert_eq!(names, vec![("log", 13), ("add", 19)]);
}

#[test]
fn python_symbols_match_the_fixture() {
    let (path, text) = fixture("python", "sample.py");
    let plugin = plugin_for("python");
    let (mut symbols, _) = plugin.parse(&path, &text).expect("parse");
    symbols.sort_by_key(|a| a.start_line);
    let names: Vec<(&str, SymbolKind, u32, u32)> = symbols
        .iter()
        .map(|symbol| {
            (
                symbol.name.as_str(),
                symbol.kind,
                symbol.start_line,
                symbol.end_line,
            )
        })
        .collect();
    assert_eq!(
        names,
        vec![
            ("add", SymbolKind::Function, 6, 8),
            ("Counter", SymbolKind::Class, 11, 16),
            ("bump", SymbolKind::Method, 14, 16),
            ("helper", SymbolKind::Function, 19, 20),
        ]
    );
}

#[test]
fn python_calls_name_callees_with_lines() {
    let (path, text) = fixture("python", "sample.py");
    let plugin = plugin_for("python");
    let (_, mut calls) = plugin.parse(&path, &text).expect("parse");
    calls.sort_by_key(|call| call.line);
    let names: Vec<(&str, u32)> = calls
        .iter()
        .map(|call| (call.name.as_str(), call.line))
        .collect();
    assert_eq!(names, vec![("log", 15), ("add", 20)]);
}

#[test]
fn node_kind_behavior_is_per_language() {
    let rust = plugin_for("rust");
    assert!(rust.is_comment("line_comment"));
    assert!(rust.is_comment("block_comment"));
    assert!(!rust.is_comment("identifier"));
    assert!(rust.is_string("string_literal"));
    let python = plugin_for("python");
    assert!(python.is_comment("comment"));
    assert!(!python.is_comment("identifier"));
    assert!(python.is_string("string"));
}

/// A third language proves the seam: trait plus local registry only,
/// no production file touched, no grammar needed for the contract.
struct WidgetLang;

struct WidgetParser;
struct WidgetBehavior;
struct WidgetCalls;
struct WidgetImports;

impl super::extract::SymbolParser for WidgetParser {
    fn parse_symbols(
        &mut self,
        _path: &str,
        text: &str,
    ) -> Result<Vec<CodeSymbol>, super::extract::ExtractError> {
        Ok(text
            .lines()
            .enumerate()
            .filter(|(_, line)| line.starts_with("widget "))
            .map(|(index, line)| CodeSymbol {
                name: line["widget ".len()..].to_string(),
                kind: SymbolKind::Function,
                start_line: index as u32 + 1,
                end_line: index as u32 + 1,
            })
            .collect())
    }
}

impl super::extract::CallSites for WidgetCalls {
    fn call_sites(
        &mut self,
        _path: &str,
        _text: &str,
    ) -> Result<Vec<super::extract::CodeCall>, super::extract::ExtractError> {
        Ok(Vec::new())
    }
}

impl super::extract::ImportPaths for WidgetImports {
    fn import_paths(
        &mut self,
        _path: &str,
        _text: &str,
    ) -> Result<Vec<String>, super::extract::ExtractError> {
        Ok(vec!["widget_dep".to_string()])
    }
}

impl super::extract::LanguageBehavior for WidgetBehavior {
    fn is_comment(&self, kind: &str) -> bool {
        kind == "remark"
    }

    fn is_string(&self, kind: &str) -> bool {
        kind == "text"
    }
}

impl LanguagePlugin for WidgetLang {
    type Parser = WidgetParser;
    type Behavior = WidgetBehavior;
    type Calls = WidgetCalls;
    type Imports = WidgetImports;

    fn id(&self) -> &'static str {
        "widget"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["widget"]
    }

    fn parser(&self) -> Result<Self::Parser, super::extract::ExtractError> {
        Ok(WidgetParser)
    }

    fn behavior(&self) -> Self::Behavior {
        WidgetBehavior
    }

    fn calls(&self) -> Result<Self::Calls, super::extract::ExtractError> {
        Ok(WidgetCalls)
    }

    fn imports(&self) -> Result<Self::Imports, super::extract::ExtractError> {
        Ok(WidgetImports)
    }
}

#[test]
fn third_language_plugs_in_behind_the_trait_only() {
    let plugin: Arc<dyn Language> = Arc::new(WidgetLang);
    assert_eq!(plugin.id(), "widget");
    assert!(plugin.extensions().contains(&"widget"));
    let (symbols, _) = plugin
        .parse("a.widget", "widget alpha\nnoise\n")
        .expect("parse");
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "alpha");
    assert!(plugin.is_comment("remark"));
    assert!(!plugin.is_comment("identifier"));
}

#[test]
fn registry_claims_markdown_by_extension() {
    let by_ext: Vec<(&str, &str)> = plugins()
        .iter()
        .flat_map(|plugin| {
            plugin
                .extensions()
                .iter()
                .map(move |ext| (*ext, plugin.id()))
        })
        .collect();
    assert!(by_ext.contains(&("md", "markdown")));
    assert!(plugin_for("markdown").extensions().contains(&"md"));
}

#[test]
fn markdown_sections_become_named_fragments() {
    let text = std::fs::read_to_string("tests/fixtures/markdown/sample.md").expect("fixture");
    let plugin = plugin_for("markdown");
    let (mut symbols, _) = plugin.parse("guide.md", &text).expect("parse");
    symbols.sort_by_key(|symbol| symbol.start_line);
    let names: Vec<(&str, super::extract::SymbolKind, u32, u32)> = symbols
        .iter()
        .map(|symbol| {
            (
                symbol.name.as_str(),
                symbol.kind,
                symbol.start_line,
                symbol.end_line,
            )
        })
        .collect();
    assert_eq!(
        names,
        vec![
            ("Module table", super::extract::SymbolKind::Section, 1, 4),
            ("Builders", super::extract::SymbolKind::Section, 5, 14),
            ("Thresholds", super::extract::SymbolKind::Section, 15, 17),
        ]
    );
}

#[test]
fn markdown_yields_no_calls_or_imports() {
    let text = std::fs::read_to_string("tests/fixtures/markdown/sample.md").expect("fixture");
    let plugin = plugin_for("markdown");
    let (_, calls) = plugin.parse("guide.md", &text).expect("parse");
    assert!(calls.is_empty());
    assert!(
        plugin
            .imports("guide.md", &text)
            .expect("imports")
            .is_empty()
    );
    assert!(!plugin.is_comment("atx_heading"));
    assert!(!plugin.is_string("paragraph"));
}

#[test]
fn markdown_preface_becomes_a_stem_named_section() {
    let plugin = super::extract::plugins()
        .into_iter()
        .find(|plugin| plugin.id() == "markdown")
        .expect("markdown registered");
    let (symbols, _) = plugin
        .parse(
            "notes.md",
            "Opening paragraph with no heading.\n\n# First\nBody.\n",
        )
        .expect("parse");
    let names: Vec<(&str, u32, u32)> = symbols
        .iter()
        .map(|symbol| (symbol.name.as_str(), symbol.start_line, symbol.end_line))
        .collect();
    assert_eq!(names, vec![("notes", 1, 2), ("First", 3, 4)]);
}

#[test]
fn rust_const_and_mod_items_become_symbols() {
    let (path, text) = fixture("rust", "const_mod.rs");
    let plugin = plugin_for("rust");
    let (mut symbols, _) = plugin.parse(&path, &text).expect("parse");
    symbols.sort_by_key(|a| a.start_line);
    let names: Vec<(&str, SymbolKind, u32, u32)> = symbols
        .iter()
        .map(|symbol| {
            (
                symbol.name.as_str(),
                symbol.kind,
                symbol.start_line,
                symbol.end_line,
            )
        })
        .collect();
    assert_eq!(
        names,
        vec![
            ("DEFAULT_TIMEOUT_MS", SymbolKind::Constant, 2, 2),
            ("cascade", SymbolKind::Module, 4, 4),
            ("inline_mod", SymbolKind::Module, 6, 8),
            ("inner", SymbolKind::Function, 7, 7),
        ]
    );
}
