use std::path::Path;

use thiserror::Error;

use crate::ast_parser::AstParser;
use fluent_types::GuidanceDoc;

#[derive(Error, Debug)]
pub enum SyncError {
    #[error("IO error: {0}")]
    Io(#[from] common_core::error::IoError),
    #[error("source file not found: {0}")]
    SourceNotFound(String),
}

common_core::impl_from_io_error!(SyncError);

/// Certified write gate for generated prose: the prose lands only when
/// every deterministic check passes — the target line resolves in the
/// source, every backticked symbol it names exists, and it fits the
/// token budget. Human prose never passes through here; curated comments
/// keep their byte-identical path in `sync_comments`.
#[must_use]
pub fn certified_write(
    source: &str,
    prose: &str,
    line: Option<u32>,
    known_symbols: &[&str],
    max_tokens: u64,
) -> Option<String> {
    if prose.trim().is_empty() {
        return None;
    }
    let line_count = source.lines().count() as u32;
    match line {
        Some(number) if number >= 1 && number <= line_count.max(1) => {}
        _ => return None,
    }
    if fluent_llm::tokens::estimate_tokens(prose) > max_tokens {
        return None;
    }
    for name in backticked_names(prose) {
        if !known_symbols.contains(&name.as_str()) {
            return None;
        }
    }
    Some(prose.to_string())
}

fn backticked_names(prose: &str) -> Vec<String> {
    prose
        .split('`')
        .enumerate()
        .filter(|(index, _)| index % 2 == 1)
        .map(|(_, name)| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Backfill curated comments into source. Returns whether bytes changed.
pub fn sync_comments(
    source_path: &Path,
    parsed_source: &str,
    doc: &GuidanceDoc,
    parser: &mut AstParser,
) -> Result<bool, SyncError> {
    let source = common_core::io::read_to_string_err(source_path)?;
    // The common case reuses the caller's parse: identical bytes need
    // no second walk. A concurrent edit falls back to parsing the new
    // bytes, so comments always land on the lines they were measured
    // against instead of clobbering a newer file with older text.
    let reparsed;
    let fresh_doc = if source == parsed_source {
        doc
    } else {
        reparsed = parser.parse_file(source_path, &source).ok();
        reparsed.as_ref().unwrap_or(doc)
    };
    let insertions = collect_comment_insertions(&source, doc, Some(fresh_doc));
    if insertions.is_empty() {
        return Ok(false);
    }
    let modified = apply_insertions(&source, insertions);
    if modified != source {
        common_core::io::write_atomic(source_path, modified.as_bytes())?;
        return Ok(true);
    }
    Ok(false)
}

fn collect_comment_insertions(
    source: &str,
    doc: &GuidanceDoc,
    fresh_doc: Option<&GuidanceDoc>,
) -> Vec<(usize, Vec<String>)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut insertions = Vec::new();

    for member in &doc.members {
        let Some(ref comment_text) = member.comment else {
            continue;
        };
        if comment_text.is_empty() || member.comment_generated {
            continue;
        }
        let line = fresh_doc
            .and_then(|fd| fd.members.iter().find(|m| m.name == member.name))
            .and_then(|m| m.line)
            .or(member.line);
        let Some(line) = line else {
            continue;
        };
        let mut idx = (line as usize).saturating_sub(1);
        // Walk back over single-line attributes: any doc block above
        // them already covers this member (never re-land curated text).
        // An adjacent plain-`//` block with identical normalized prose
        // also covers it: re-emitting the member comment as `///` next to
        // the same text only duplicates it (the sidecar keeps the copy).
        // Unrelated `//` notes do not cover: the walk stops at the first
        // non-attribute, non-comment line either way.
        let mut covered = false;
        while idx > 0 {
            let prev_line = lines[idx - 1].trim();
            if prev_line.starts_with("///") || prev_line.starts_with("//!") {
                covered = true;
                break;
            }
            if prev_line.starts_with("#[") && prev_line.ends_with(']') {
                idx -= 1;
                continue;
            }
            break;
        }
        if !covered {
            let mut probe = idx;
            let mut slash_block = Vec::new();
            while probe > 0 {
                let prev = lines[probe - 1].trim();
                let Some(rest) = prev.strip_prefix("//") else {
                    break;
                };
                if rest.starts_with('/') || rest.starts_with('!') {
                    break;
                }
                slash_block.push(rest.trim());
                probe -= 1;
            }
            slash_block.reverse();
            if !slash_block.is_empty()
                && normalize_comment_block(&slash_block.join("\n"))
                    == normalize_comment_block(comment_text)
            {
                covered = true;
            }
        }
        if covered {
            continue;
        }
        let comment_lines: Vec<String> = comment_text
            .as_str()
            .split('\n')
            .map(|l| {
                // No trailing whitespace: a bare `///` marks a blank
                // separator line. Emitting `/// ` (with the space) makes
                // the next rustfmt pass dirty the file while the prose
                // gate (rightly) refuses the whitespace-only churn — a
                // self-sustaining stale loop.
                if l.trim().is_empty() {
                    "///".to_string()
                } else {
                    format!("/// {l}")
                }
            })
            .collect();
        if !comment_lines.is_empty() {
            insertions.push((idx, comment_lines));
        }
    }
    insertions
}

/// Normalize comment prose for duplicate detection: per-line trim,
/// blank-marker agnostic (`///` vs `//` prefixes are stripped by the
/// callers), so byte-identical prose compares equal across styles.
fn normalize_comment_block(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn apply_insertions(source: &str, mut insertions: Vec<(usize, Vec<String>)>) -> String {
    if insertions.is_empty() {
        return source.to_string();
    }
    let lines: Vec<&str> = source.lines().collect();
    insertions.sort_by_key(|(idx, _)| *idx);

    let mut result = String::new();
    let mut line_idx = 0;

    for (insert_idx, comment_lines) in &insertions {
        while line_idx < *insert_idx && line_idx < lines.len() {
            result.push_str(lines[line_idx]);
            result.push('\n');
            line_idx += 1;
        }
        for comment_line in comment_lines {
            result.push_str(comment_line);
            result.push('\n');
        }
    }

    while line_idx < lines.len() {
        result.push_str(lines[line_idx]);
        result.push('\n');
        line_idx += 1;
    }

    // Preserve the source's trailing-newline state exactly.
    if !source.ends_with('\n') && result.ends_with('\n') {
        result.pop();
    }
    result
}

#[cfg(test)]
#[path = "../../tests/certified_commentary.rs"]
mod certified_commentary_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::common::make_test_doc;
    use fluent_types::{GuidanceDoc, Member, MemberType, Meta};

    #[test]
    fn test_insert_comment_on_function() {
        let source = "pub fn hello() void {\n    return;\n}\n";
        let doc = GuidanceDoc {
            meta: Meta {
                source: "test.zig".into(),
                ..make_test_doc().meta
            },
            members: vec![Member {
                type_name: MemberType::FnDecl,
                name: "hello".into(),
                comment: Some("Greets the user.".into()),
                line: Some(1),
                ..Member::default()
            }],
            ..make_test_doc()
        };

        let insertions = collect_comment_insertions(source, &doc, None);
        let result = apply_insertions(source, insertions);
        assert!(result.starts_with("/// Greets the user.\npub fn hello"));
    }

    #[test]
    fn test_skip_existing_comment() {
        let source = "/// Existing doc\npub fn foo() void {}\n";
        let doc = GuidanceDoc {
            meta: Meta {
                source: "test.zig".into(),
                ..make_test_doc().meta
            },
            members: vec![Member {
                type_name: MemberType::FnDecl,
                name: "foo".into(),
                comment: Some("Existing doc".into()),
                line: Some(2),
                ..Member::default()
            }],
            ..make_test_doc()
        };

        let insertions = collect_comment_insertions(source, &doc, None);
        assert!(
            insertions.is_empty(),
            "should not insert when comment exists"
        );
    }

    #[test]
    fn blank_lines_render_without_trailing_whitespace() {
        // A blank separator inside a stored comment must render as bare
        // `///`: the `/// ` spelling (trailing space) dirties rustfmt
        // while the prose gate rightly refuses the whitespace-only fix,
        // a self-sustaining stale loop.
        let source = "pub fn foo() void {}\n";
        let doc = GuidanceDoc {
            meta: Meta {
                source: "test.zig".into(),
                ..make_test_doc().meta
            },
            members: vec![Member {
                type_name: MemberType::FnDecl,
                name: "foo".into(),
                comment: Some("Line one.\n\nLine two.".into()),
                line: Some(1),
                ..Member::default()
            }],
            ..make_test_doc()
        };

        let insertions = collect_comment_insertions(source, &doc, None);
        let result = apply_insertions(source, insertions);
        assert!(
            result.starts_with("/// Line one.\n///\n/// Line two.\npub fn foo"),
            "blank lines must not carry trailing whitespace: {result:?}"
        );
        assert!(
            !result.lines().any(|line| line != line.trim_end()),
            "no trailing whitespace anywhere: {result:?}"
        );
    }

    #[test]
    fn adjacent_plain_comment_with_identical_prose_is_not_duplicated() {
        // The member comment preserved in the sidecar matches the `//`
        // prose already in the source: re-emitting it as `///` would only
        // duplicate the text (and churn mtimes/line numbers every sync).
        let source = "// Resolved snapshot view.\nfn resolved() void {}\n";
        let doc = GuidanceDoc {
            meta: Meta {
                source: "test.zig".into(),
                ..make_test_doc().meta
            },
            members: vec![Member {
                type_name: MemberType::FnDecl,
                name: "resolved".into(),
                comment: Some("Resolved snapshot view.".into()),
                line: Some(2),
                ..Member::default()
            }],
            ..make_test_doc()
        };

        let insertions = collect_comment_insertions(source, &doc, None);
        assert!(
            insertions.is_empty(),
            "identical adjacent `//` prose must count as covered"
        );
    }

    #[test]
    fn unrelated_plain_comment_does_not_block_curated_doc() {
        // A `//` note with different text is not the member's prose: the
        // curated comment still lands (directly above the member, so the
        // doc block stays associated).
        let source = "// TODO: revisit\nfn foo() void {}\n";
        let doc = GuidanceDoc {
            meta: Meta {
                source: "test.zig".into(),
                ..make_test_doc().meta
            },
            members: vec![Member {
                type_name: MemberType::FnDecl,
                name: "foo".into(),
                comment: Some("Does foo.".into()),
                line: Some(2),
                ..Member::default()
            }],
            ..make_test_doc()
        };

        let insertions = collect_comment_insertions(source, &doc, None);
        let result = apply_insertions(source, insertions);
        assert!(
            result.starts_with("// TODO: revisit\n/// Does foo.\nfn foo"),
            "curated doc lands below the unrelated note: {result:?}"
        );
    }

    #[test]
    fn test_no_comment_is_noop() {
        let source = "pub fn foo() void {}\n";
        let doc = GuidanceDoc {
            meta: Meta {
                source: "test.zig".into(),
                ..make_test_doc().meta
            },
            members: vec![Member {
                type_name: MemberType::FnDecl,
                name: "foo".into(),
                comment: None,
                line: Some(1),
                ..Member::default()
            }],
            ..make_test_doc()
        };

        let insertions = collect_comment_insertions(source, &doc, None);
        assert!(insertions.is_empty(), "expected empty");
    }
}
