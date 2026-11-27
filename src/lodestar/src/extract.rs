//! Tree-sitter extraction behind a language-plugin seam: one trait
//! per language, grammars behind associated types, no per-language
//! branches in callers. Rust and Python ship; a third language costs
//! a trait impl plus a registry entry, never a pipeline edit.

use std::sync::Arc;

/// What a definition is: functions (and methods), types, nothing else
/// yet. Callers match on this, never on grammar node names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SymbolKind {
    Function,
    Class,
    Method,
    /// Module declaration (`mod foo;` or inline): the file that
    /// names the namespace, not the namespace's contents.
    Module,
    /// Named constant or static: queryable definitions like
    /// functions, never callees.
    Constant,
    /// Markdown document section (heading span, no calls).
    Section,
}

/// One definition: name, kind, and 1-based line span.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodeSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub start_line: u32,
    pub end_line: u32,
}

/// One unresolved call site: callee text as written, 1-based line.
/// Binding to definitions lands in M9; M4 records the raw material.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodeCall {
    pub name: String,
    pub line: u32,
}

/// One file's extracted symbols plus call sites.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileSymbols {
    pub path: String,
    pub symbols: Vec<CodeSymbol>,
    pub calls: Vec<CodeCall>,
    /// Raw import specifiers as written (`a::b::c`, `x.y`, `.mod` for
    /// relative): resolution against the file set lands in M9.
    #[serde(default)]
    pub imports: Vec<String>,
}

/// Store key for the per-file symbol table (written by parsing).
pub const FILE_SYMBOLS_KEY: &str = "index.symbols";

/// Extraction failure: grammar load (packaging bug, fail loud) or a
/// per-file parse problem (reported, never silent).
#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("grammar failed to load for {0}")]
    Grammar(&'static str),
    #[error("parse failed for {0}: {1}")]
    Parse(String, String),
}

/// Tree-sitter definition extraction for one language.
pub trait SymbolParser {
    /// Definitions in order. Best effort: error nodes are skipped,
    /// never fatal — per-file isolation holds here too.
    fn parse_symbols(&mut self, path: &str, text: &str) -> Result<Vec<CodeSymbol>, ExtractError>;
}

/// Unresolved call-site collection for one language. Names are
/// recorded as written; binding lands in M9.
pub trait CallSites {
    /// Call sites in order; error nodes are skipped, never fatal.
    fn call_sites(&mut self, path: &str, text: &str) -> Result<Vec<CodeCall>, ExtractError>;
}

/// Unresolved import-specifier collection for one language. Raw
/// texts as written (`a::b::c`, `x.y`, leading dots for relative);
/// binding them to files lands in M9.
pub trait ImportPaths {
    /// Import specifiers in order; error nodes are skipped, never fatal.
    fn import_paths(&mut self, path: &str, text: &str) -> Result<Vec<String>, ExtractError>;
}

/// Per-language node-kind knowledge: comment and string spellings
/// differ per grammar, so they live behind the trait instead of in
/// stringly-typed callers.
pub trait LanguageBehavior {
    /// True for comment node kinds (`line_comment`, `comment`, …).
    fn is_comment(&self, node_kind: &str) -> bool;
    /// True for string-literal node kinds.
    fn is_string(&self, node_kind: &str) -> bool;
}

/// One language: grammar plus behavior plus call extraction behind
/// associated types, so M9 can swap resolution without touching
/// parsing and a new language costs a trait impl, never a branch.
pub trait LanguagePlugin: Send + Sync {
    type Parser: SymbolParser;
    type Behavior: LanguageBehavior;
    type Calls: CallSites;
    type Imports: ImportPaths;

    /// Stable id (`rust`, `python`, …).
    fn id(&self) -> &'static str;
    /// File extensions without dots.
    fn extensions(&self) -> &'static [&'static str];
    /// Fresh parser (grammars are per-call: cheap, stateless, correct
    /// under concurrency; pooling waits for M6 profile evidence).
    fn parser(&self) -> Result<Self::Parser, ExtractError>;
    /// Node-kind knowledge.
    fn behavior(&self) -> Self::Behavior;
    /// Call-site extractor.
    fn calls(&self) -> Result<Self::Calls, ExtractError>;
    /// Import-specifier extractor.
    fn imports(&self) -> Result<Self::Imports, ExtractError>;
}

/// Object-safe facade for heterogeneous registries: one `Vec` holds
/// every language. Blanket-implemented, so the dispatch surface can
/// never drift from the plugin contract.
pub trait Language: Send + Sync {
    /// Stable id (`rust`, `python`, …).
    fn id(&self) -> &'static str;
    /// File extensions without dots.
    fn extensions(&self) -> &'static [&'static str];
    /// Definitions plus call sites, in one pass.
    fn parse(
        &self,
        path: &str,
        text: &str,
    ) -> Result<(Vec<CodeSymbol>, Vec<CodeCall>), ExtractError>;
    /// Import specifiers as written, in order.
    fn imports(&self, path: &str, text: &str) -> Result<Vec<String>, ExtractError>;
    /// True for comment node kinds.
    fn is_comment(&self, node_kind: &str) -> bool;
    /// True for string-literal node kinds.
    fn is_string(&self, node_kind: &str) -> bool;
}

impl<T: LanguagePlugin> Language for T {
    fn id(&self) -> &'static str {
        LanguagePlugin::id(self)
    }

    fn extensions(&self) -> &'static [&'static str] {
        LanguagePlugin::extensions(self)
    }

    fn parse(
        &self,
        path: &str,
        text: &str,
    ) -> Result<(Vec<CodeSymbol>, Vec<CodeCall>), ExtractError> {
        let mut parser = self.parser()?;
        let symbols = parser.parse_symbols(path, text)?;
        let mut calls = self.calls()?;
        let call_sites = calls.call_sites(path, text)?;
        Ok((symbols, call_sites))
    }

    fn imports(&self, path: &str, text: &str) -> Result<Vec<String>, ExtractError> {
        let mut imports = self.imports()?;
        imports.import_paths(path, text)
    }

    fn is_comment(&self, node_kind: &str) -> bool {
        self.behavior().is_comment(node_kind)
    }

    fn is_string(&self, node_kind: &str) -> bool {
        self.behavior().is_string(node_kind)
    }
}

/// Slice of source backing a node; clamps out-of-range spans instead
/// of panicking on grammar quirks.
fn text_of<'a>(node: tree_sitter::Node, text: &'a str) -> &'a str {
    let bytes = text.as_bytes();
    let range = node.byte_range();
    let end = range.end.min(bytes.len());
    let start = range.start.min(end);
    std::str::from_utf8(&bytes[start..end]).unwrap_or("")
}

/// Named child field as source text.
fn field_text<'a>(node: tree_sitter::Node, text: &'a str, field: &str) -> Option<&'a str> {
    node.child_by_field_name(field)
        .map(|child| text_of(child, text))
}

/// 1-based line span of a node.
fn line_span(node: tree_sitter::Node) -> (u32, u32) {
    (
        node.start_position().row as u32 + 1,
        node.end_position().row as u32 + 1,
    )
}

/// True while walking up past neutral wrappers (blocks, bodies,
/// decorators) and the ancestor arrives first; false when a stop
/// node (e.g. a nested function) arrives first.
fn enclosed_in(mut node: Option<tree_sitter::Node>, ancestor_kind: &str, stop_kind: &str) -> bool {
    while let Some(parent) = node {
        let kind = parent.kind();
        if kind == ancestor_kind {
            return true;
        }
        if kind == stop_kind {
            return false;
        }
        node = parent.parent();
    }
    false
}

/// Parse `text` with a fresh grammar-loaded parser.
fn parse_tree(
    parser: &mut tree_sitter::Parser,
    language: &tree_sitter::Language,
    language_name: &'static str,
    path: &str,
    text: &str,
) -> Result<tree_sitter::Tree, ExtractError> {
    parser
        .set_language(language)
        .map_err(|_| ExtractError::Grammar(language_name))?;
    parser
        .parse(text, None)
        .ok_or_else(|| ExtractError::Parse(path.to_string(), "no tree produced".to_string()))
}

/// Rust definitions and call sites.
pub struct RustExtractor {
    inner: tree_sitter::Parser,
}

impl RustExtractor {
    fn walk(
        node: tree_sitter::Node,
        text: &str,
        symbols: &mut Vec<CodeSymbol>,
        calls: &mut Vec<CodeCall>,
        imports: &mut Vec<String>,
    ) {
        if node.is_error() {
            return;
        }
        match node.kind() {
            "function_item" => {
                if let Some(name) = field_text(node, text, "name") {
                    let kind = if enclosed_in(node.parent(), "impl_item", "function_item") {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Function
                    };
                    let (start_line, end_line) = line_span(node);
                    symbols.push(CodeSymbol {
                        name: name.to_string(),
                        kind,
                        start_line,
                        end_line,
                    });
                }
            }
            "struct_item" | "enum_item" | "trait_item" => {
                if let Some(name) = field_text(node, text, "name") {
                    let (start_line, end_line) = line_span(node);
                    symbols.push(CodeSymbol {
                        name: name.to_string(),
                        kind: SymbolKind::Class,
                        start_line,
                        end_line,
                    });
                }
            }
            "const_item" => {
                if let Some(name) = field_text(node, text, "name") {
                    let (start_line, end_line) = line_span(node);
                    symbols.push(CodeSymbol {
                        name: name.to_string(),
                        kind: SymbolKind::Constant,
                        start_line,
                        end_line,
                    });
                }
            }
            "mod_item" => {
                if let Some(name) = field_text(node, text, "name") {
                    let (start_line, end_line) = line_span(node);
                    symbols.push(CodeSymbol {
                        name: name.to_string(),
                        kind: SymbolKind::Module,
                        start_line,
                        end_line,
                    });
                }
            }
            "call_expression" => {
                if let Some(callee) = node.child_by_field_name("function") {
                    calls.push(CodeCall {
                        name: text_of(callee, text).to_string(),
                        line: callee.start_position().row as u32 + 1,
                    });
                }
            }
            "use_declaration" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    rust_use_paths(argument, text, "", imports);
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            Self::walk(child, text, symbols, calls, imports);
        }
    }
}

/// One `use` argument expanded to full paths: groups unfold, aliases
/// keep their target, globs keep their prefix. Unknown shapes skip —
/// an import is a hint, never a load-bearing parse.
fn rust_use_paths(node: tree_sitter::Node, text: &str, prefix: &str, out: &mut Vec<String>) {
    match node.kind() {
        "identifier" | "scoped_identifier" => {
            let mut full = String::from(prefix);
            full.push_str(text_of(node, text));
            out.push(full);
        }
        "use_as_clause" => {
            if let Some(path) = node.child_by_field_name("path") {
                rust_use_paths(path, text, prefix, out);
            }
        }
        "use_wildcard" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "identifier" || child.kind() == "scoped_identifier" {
                    rust_use_paths(child, text, prefix, out);
                    break;
                }
            }
        }
        "scoped_use_list" => {
            if let (Some(path), Some(list)) = (
                node.child_by_field_name("path"),
                node.child_by_field_name("list"),
            ) {
                let mut full = String::from(prefix);
                full.push_str(text_of(path, text));
                full.push_str("::");
                rust_use_paths(list, text, &full, out);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                rust_use_paths(child, text, prefix, out);
            }
        }
        _ => {}
    }
}

impl SymbolParser for RustExtractor {
    fn parse_symbols(&mut self, path: &str, text: &str) -> Result<Vec<CodeSymbol>, ExtractError> {
        let language: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
        let tree = parse_tree(&mut self.inner, &language, "rust", path, text)?;
        let mut symbols = Vec::new();
        let mut calls = Vec::new();
        let mut imports = Vec::new();
        Self::walk(
            tree.root_node(),
            text,
            &mut symbols,
            &mut calls,
            &mut imports,
        );
        Ok(symbols)
    }
}

impl CallSites for RustExtractor {
    fn call_sites(&mut self, path: &str, text: &str) -> Result<Vec<CodeCall>, ExtractError> {
        let language: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
        let tree = parse_tree(&mut self.inner, &language, "rust", path, text)?;
        let mut symbols = Vec::new();
        let mut calls = Vec::new();
        let mut imports = Vec::new();
        Self::walk(
            tree.root_node(),
            text,
            &mut symbols,
            &mut calls,
            &mut imports,
        );
        Ok(calls)
    }
}

impl ImportPaths for RustExtractor {
    fn import_paths(&mut self, path: &str, text: &str) -> Result<Vec<String>, ExtractError> {
        let language: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
        let tree = parse_tree(&mut self.inner, &language, "rust", path, text)?;
        let mut symbols = Vec::new();
        let mut calls = Vec::new();
        let mut imports = Vec::new();
        Self::walk(
            tree.root_node(),
            text,
            &mut symbols,
            &mut calls,
            &mut imports,
        );
        Ok(imports)
    }
}

/// Rust node-kind knowledge: comments and string literals.
#[derive(Debug, Clone, Copy, Default)]
pub struct RustBehavior;

impl LanguageBehavior for RustBehavior {
    fn is_comment(&self, node_kind: &str) -> bool {
        matches!(node_kind, "line_comment" | "block_comment")
    }

    fn is_string(&self, node_kind: &str) -> bool {
        matches!(node_kind, "string_literal" | "raw_string_literal")
    }
}

/// Rust language plugin: grammar plus behavior. Stateless; parsers
/// are built per call so concurrent waves never share one.
#[derive(Debug, Clone, Copy, Default)]
pub struct RustPlugin;

impl LanguagePlugin for RustPlugin {
    type Parser = RustExtractor;
    type Behavior = RustBehavior;
    type Calls = RustExtractor;
    type Imports = RustExtractor;

    fn id(&self) -> &'static str {
        "rust"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["rs"]
    }

    fn parser(&self) -> Result<Self::Parser, ExtractError> {
        Ok(RustExtractor {
            inner: tree_sitter::Parser::new(),
        })
    }

    fn behavior(&self) -> Self::Behavior {
        RustBehavior
    }

    fn calls(&self) -> Result<Self::Calls, ExtractError> {
        Ok(RustExtractor {
            inner: tree_sitter::Parser::new(),
        })
    }

    fn imports(&self) -> Result<Self::Imports, ExtractError> {
        Ok(RustExtractor {
            inner: tree_sitter::Parser::new(),
        })
    }
}

/// Python definitions and call sites.
pub struct PythonExtractor {
    inner: tree_sitter::Parser,
}

impl PythonExtractor {
    fn walk(
        node: tree_sitter::Node,
        text: &str,
        symbols: &mut Vec<CodeSymbol>,
        calls: &mut Vec<CodeCall>,
        imports: &mut Vec<String>,
    ) {
        if node.is_error() {
            return;
        }
        match node.kind() {
            "function_definition" => {
                if let Some(name) = field_text(node, text, "name") {
                    let kind =
                        if enclosed_in(node.parent(), "class_definition", "function_definition") {
                            SymbolKind::Method
                        } else {
                            SymbolKind::Function
                        };
                    let (start_line, end_line) = line_span(node);
                    symbols.push(CodeSymbol {
                        name: name.to_string(),
                        kind,
                        start_line,
                        end_line,
                    });
                }
            }
            "class_definition" => {
                if let Some(name) = field_text(node, text, "name") {
                    let (start_line, end_line) = line_span(node);
                    symbols.push(CodeSymbol {
                        name: name.to_string(),
                        kind: SymbolKind::Class,
                        start_line,
                        end_line,
                    });
                }
            }
            "call" => {
                if let Some(callee) = node.child_by_field_name("function") {
                    calls.push(CodeCall {
                        name: text_of(callee, text).to_string(),
                        line: callee.start_position().row as u32 + 1,
                    });
                }
            }
            "import_statement" => {
                if let Some(name) = node.child_by_field_name("name") {
                    imports.push(text_of(name, text).to_string());
                }
            }
            "import_from_statement" => {
                if let Some(module) = node.child_by_field_name("module_name") {
                    if module.kind() == "dotted_name" {
                        imports.push(text_of(module, text).to_string());
                    } else if module.kind() == "relative_import" {
                        imports.push(relative_specifier(module, text));
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            Self::walk(child, text, symbols, calls, imports);
        }
    }
}

/// Relative `from` specifier as leading dots plus the module suffix:
/// `.mod`, `..pkg`, or bare dots when no module follows. The resolver
/// counts the dots; an empty module resolves to nothing.
fn relative_specifier(node: tree_sitter::Node, text: &str) -> String {
    let mut level = 0usize;
    let mut suffix = String::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "import_prefix" {
            level = text_of(child, text).chars().filter(|ch| *ch == '.').count();
        } else if child.kind() == "dotted_name" {
            suffix = text_of(child, text).to_string();
        }
    }
    let mut raw = ".".repeat(level.max(1));
    raw.push_str(&suffix);
    raw
}

impl SymbolParser for PythonExtractor {
    fn parse_symbols(&mut self, path: &str, text: &str) -> Result<Vec<CodeSymbol>, ExtractError> {
        let language: tree_sitter::Language = tree_sitter_python::LANGUAGE.into();
        let tree = parse_tree(&mut self.inner, &language, "python", path, text)?;
        let mut symbols = Vec::new();
        let mut calls = Vec::new();
        let mut imports = Vec::new();
        Self::walk(
            tree.root_node(),
            text,
            &mut symbols,
            &mut calls,
            &mut imports,
        );
        Ok(symbols)
    }
}

impl CallSites for PythonExtractor {
    fn call_sites(&mut self, path: &str, text: &str) -> Result<Vec<CodeCall>, ExtractError> {
        let language: tree_sitter::Language = tree_sitter_python::LANGUAGE.into();
        let tree = parse_tree(&mut self.inner, &language, "python", path, text)?;
        let mut symbols = Vec::new();
        let mut calls = Vec::new();
        let mut imports = Vec::new();
        Self::walk(
            tree.root_node(),
            text,
            &mut symbols,
            &mut calls,
            &mut imports,
        );
        Ok(calls)
    }
}

impl ImportPaths for PythonExtractor {
    fn import_paths(&mut self, path: &str, text: &str) -> Result<Vec<String>, ExtractError> {
        let language: tree_sitter::Language = tree_sitter_python::LANGUAGE.into();
        let tree = parse_tree(&mut self.inner, &language, "python", path, text)?;
        let mut symbols = Vec::new();
        let mut calls = Vec::new();
        let mut imports = Vec::new();
        Self::walk(
            tree.root_node(),
            text,
            &mut symbols,
            &mut calls,
            &mut imports,
        );
        Ok(imports)
    }
}

/// Python node-kind knowledge.
#[derive(Debug, Clone, Copy, Default)]
pub struct PythonBehavior;

impl LanguageBehavior for PythonBehavior {
    fn is_comment(&self, node_kind: &str) -> bool {
        node_kind == "comment"
    }

    fn is_string(&self, node_kind: &str) -> bool {
        node_kind == "string"
    }
}

/// Python language plugin.
#[derive(Debug, Clone, Copy, Default)]
pub struct PythonPlugin;

impl LanguagePlugin for PythonPlugin {
    type Parser = PythonExtractor;
    type Behavior = PythonBehavior;
    type Calls = PythonExtractor;
    type Imports = PythonExtractor;

    fn id(&self) -> &'static str {
        "python"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["py"]
    }

    fn parser(&self) -> Result<Self::Parser, ExtractError> {
        Ok(PythonExtractor {
            inner: tree_sitter::Parser::new(),
        })
    }

    fn behavior(&self) -> Self::Behavior {
        PythonBehavior
    }

    fn calls(&self) -> Result<Self::Calls, ExtractError> {
        Ok(PythonExtractor {
            inner: tree_sitter::Parser::new(),
        })
    }

    fn imports(&self) -> Result<Self::Imports, ExtractError> {
        Ok(PythonExtractor {
            inner: tree_sitter::Parser::new(),
        })
    }
}

/// Markdown section splitter: ATX headings outside fenced code
/// blocks delimit fragments; leading prose becomes a stem-named
/// preface. Deliberately not a CommonMark parser — indented code
/// blocks and lazy continuations are out of scope, fenced blocks
/// are tracked so fenced `#` lines never split. No tree-sitter
/// grammar exists on this path by design: headings are line syntax,
// which keeps prose out of the grammar-audit fixtures.
/// Markdown section splitter: ATX headings outside fenced code
/// blocks delimit fragments; leading prose becomes a stem-named
/// preface. Deliberately not a CommonMark parser — indented code
/// blocks and lazy continuations are out of scope, fenced blocks
/// are tracked so fenced `#` lines never split. No tree-sitter
/// grammar exists on this path by design: headings are line syntax,
/// which keeps prose out of the grammar-audit fixtures.
fn markdown_sections(text: &str, stem: &str) -> Vec<CodeSymbol> {
    let lines: Vec<&str> = text.lines().collect();
    let mut bounds: Vec<(usize, String)> = Vec::new();
    let mut in_fence = false;
    for (index, line) in lines.iter().enumerate() {
        let stripped = line.trim_start();
        if stripped.starts_with("```") || stripped.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = stripped.chars().take_while(|c| *c == '#').count();
        let rest = &stripped[hashes.min(stripped.len())..];
        if (1..=6).contains(&hashes) && (rest.is_empty() || rest.starts_with([' ', '\t'])) {
            let mut name = rest.trim().to_string();
            while name.ends_with('#') {
                name.pop();
            }
            bounds.push((index, name.trim_end().to_string()));
        }
    }
    let mut symbols = Vec::new();
    if bounds.is_empty() {
        if lines.iter().any(|line| !line.trim().is_empty()) {
            symbols.push(CodeSymbol {
                name: stem.to_string(),
                kind: SymbolKind::Section,
                start_line: 1,
                end_line: lines.len() as u32,
            });
        }
        return symbols;
    }
    if bounds[0].0 > 0
        && lines[..bounds[0].0]
            .iter()
            .any(|line| !line.trim().is_empty())
    {
        symbols.push(CodeSymbol {
            name: stem.to_string(),
            kind: SymbolKind::Section,
            start_line: 1,
            end_line: bounds[0].0 as u32,
        });
    }
    for (position, (start, name)) in bounds.iter().enumerate() {
        let end = bounds
            .get(position + 1)
            .map_or(lines.len(), |(next, _)| *next);
        symbols.push(CodeSymbol {
            name: name.clone(),
            kind: SymbolKind::Section,
            start_line: *start as u32 + 1,
            end_line: end as u32,
        });
    }
    symbols
}

/// Markdown parser: line scanner, no grammar to load and nothing
/// that can fail on prose — unparseable input is not a concept
/// here, so every file yields sections or nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkdownParser;

impl SymbolParser for MarkdownParser {
    fn parse_symbols(&mut self, path: &str, text: &str) -> Result<Vec<CodeSymbol>, ExtractError> {
        let stem = path
            .rsplit('/')
            .next()
            .unwrap_or(path)
            .strip_suffix(".md")
            .unwrap_or(path);
        Ok(markdown_sections(text, stem))
    }
}

/// Markdown node-kind knowledge: no tree-sitter nodes flow through
/// this parser, so every kind answers false by construction.
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkdownBehavior;

impl LanguageBehavior for MarkdownBehavior {
    fn is_comment(&self, _kind: &str) -> bool {
        false
    }

    fn is_string(&self, _kind: &str) -> bool {
        false
    }
}

/// Markdown calls: prose cites, it never calls. Empty by design —
/// relationship rows stay code-only, so no prose span can invent
/// a call edge.
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkdownCalls;

impl CallSites for MarkdownCalls {
    fn call_sites(&mut self, _path: &str, _text: &str) -> Result<Vec<CodeCall>, ExtractError> {
        Ok(Vec::new())
    }
}

/// Markdown imports: none. Prose links are not module specifiers
/// and must never enter the dependents graph as edges.
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkdownImports;

impl ImportPaths for MarkdownImports {
    fn import_paths(&mut self, _path: &str, _text: &str) -> Result<Vec<String>, ExtractError> {
        Ok(Vec::new())
    }
}

/// Markdown language plugin: sections as fragments, no calls, no
/// imports. Claimed by extension like every other language.
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkdownPlugin;

impl LanguagePlugin for MarkdownPlugin {
    type Parser = MarkdownParser;
    type Behavior = MarkdownBehavior;
    type Calls = MarkdownCalls;
    type Imports = MarkdownImports;

    fn id(&self) -> &'static str {
        "markdown"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["md"]
    }

    fn parser(&self) -> Result<Self::Parser, ExtractError> {
        Ok(MarkdownParser)
    }

    fn behavior(&self) -> Self::Behavior {
        MarkdownBehavior
    }

    fn calls(&self) -> Result<Self::Calls, ExtractError> {
        Ok(MarkdownCalls)
    }

    fn imports(&self) -> Result<Self::Imports, ExtractError> {
        Ok(MarkdownImports)
    }
}

/// Registry: every shipped language behind the object-safe facade.
/// Adding a language extends this list; no caller branches on it.
#[must_use]
pub fn plugins() -> Vec<Arc<dyn Language>> {
    vec![
        Arc::new(RustPlugin),
        Arc::new(PythonPlugin),
        Arc::new(MarkdownPlugin),
    ]
}

/// Dispatch by extension (`rs`, not `.rs`).
#[must_use]
pub fn plugin_for(extension: &str) -> Option<Arc<dyn Language>> {
    let ext = extension.strip_prefix('.').unwrap_or(extension);
    plugins()
        .into_iter()
        .find(|plugin| plugin.extensions().contains(&ext))
}

/// Extract one file through the registry: `None` when no language
/// claims the extension, `Err` only on infrastructure failure
/// (grammar load) — never on file content.
pub fn extract_file(
    plugins: &[Arc<dyn Language>],
    path: &str,
    text: &str,
) -> Result<Option<FileSymbols>, ExtractError> {
    let Some((_, ext)) = path.rsplit_once('.') else {
        return Ok(None);
    };
    let Some(plugin) = plugins
        .iter()
        .find(|plugin| plugin.extensions().contains(&ext))
    else {
        return Ok(None);
    };
    let (symbols, calls) = plugin.parse(path, text)?;
    let imports = plugin.imports(path, text)?;
    Ok(Some(FileSymbols {
        path: path.to_string(),
        symbols,
        calls,
        imports,
    }))
}
