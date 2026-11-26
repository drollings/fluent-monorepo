//! Golden-text leak lint: shipped product code must not contain
//! golden query text. Multi-word queries only; `literal` goldens are
//! out of scope (they quote code by construction, so scanning code
//! for them can only find the corpus quoting itself); matches inside
//! a query's own golden answer files are not leaks. `tests/` dirs,
//! `doc/` project docs, `bench/` harness, inline `#[cfg(test)]`
//! regions, and golden files are out of scope by construction, never
//! by pattern list (test code naming goldens is legitimate TDD).

use std::path::{Path, PathBuf};

/// Text-bearing extensions worth scanning; binaries and generated
/// lockfiles never match golden prose.
const SCAN_EXTENSIONS: &[&str] = &["rs", "md", "toml", "json", "txt", "jsonl", "yaml", "yml"];

/// Directories that never carry shipped product code.
const SKIP_DIRS: &[&str] = &["tests", "bench", "doc"];

/// One golden query as far as the lint is concerned: identity, text,
/// answer paths, and battery class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoldenQuery {
    /// Golden id.
    pub id: String,
    /// Verbatim query text.
    pub text: String,
    /// Workspace-relative answer paths.
    pub relevant: Vec<String>,
    /// Battery class (`identifier`, `concept`, `relational`,
    /// `literal`, `doc-prose`, `negative`).
    pub class: String,
}

/// One leaked golden query found in shipped code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leak {
    /// File carrying the golden text.
    pub file: PathBuf,
    /// Golden id the text came from.
    pub query_id: String,
    /// Leaked query text.
    pub query: String,
}

/// Byte ranges of inline `#[cfg(test)]` modules: test code may name
/// goldens (that is how mechanism tests are written), so it never
/// counts. Naive brace matching, fail-open: unbalanced input skips
/// nothing rather than hiding hits. An attribute is only honored
/// when a `{` opens before any `;`, so `use`/`const` items under the
/// attribute cannot swallow a later unrelated module.
fn test_module_ranges(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(attr) = text[cursor..].find("#[cfg(test)]") {
        let after = cursor + attr + "#[cfg(test)]".len();
        let rest = text[after..].trim_start();
        let Some(open_rel) = rest.find('{') else {
            break;
        };
        // A `;` before the brace means a `use`/`const`/declaration,
        // not a module body: step past the attribute and keep
        // scanning so a later test module is still found.
        if rest[..open_rel].contains(';') {
            cursor = after;
            continue;
        }
        let open = after + open_rel;
        let mut depth = 0usize;
        let mut end = None;
        for (index, byte) in bytes[open..].iter().enumerate() {
            match byte {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + index + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        match end {
            Some(stop) => {
                ranges.push((open, stop));
                cursor = stop;
            }
            // Unbalanced: fail open (scan everything) rather than
            // silently dropping hits.
            None => break,
        }
    }
    ranges
}

/// Scan `root` for golden query text in shipped product code.
/// Single-token queries never fire (symbol names collide
/// legitimately); results sort by file then id so output is
/// deterministic across filesystems.
#[must_use]
pub fn find_leaks(queries: &[GoldenQuery], root: &Path) -> Vec<Leak> {
    let lintable: Vec<&GoldenQuery> = queries
        .iter()
        .filter(|query| query.class != "literal")
        .filter(|query| query.text.split_whitespace().count() >= 2)
        .collect();
    if lintable.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Leak> = Vec::new();
    common_core::walk::walk_files(root, SCAN_EXTENSIONS, |path| {
        if path
            .components()
            .any(|part| SKIP_DIRS.iter().any(|skip| part.as_os_str() == *skip))
        {
            return;
        }
        if path.to_string_lossy().contains("golden") {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        if common_core::walk::sniff_is_binary(&bytes) {
            return;
        }
        let text = String::from_utf8_lossy(&bytes);
        let test_ranges = if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            test_module_ranges(&text)
        } else {
            Vec::new()
        };
        let relative = path
            .strip_prefix(root)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        for query in &lintable {
            if !text.contains(query.text.as_str()) {
                continue;
            }
            if query.relevant.contains(&relative) {
                continue;
            }
            let at = text.find(query.text.as_str()).unwrap_or(usize::MAX);
            if test_ranges
                .iter()
                .any(|(start, stop)| at >= *start && at < *stop)
            {
                continue;
            }
            out.push(Leak {
                file: path.to_path_buf(),
                query_id: query.id.clone(),
                query: query.text.clone(),
            });
        }
    });
    out.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.query_id.cmp(&b.query_id))
    });
    out
}
