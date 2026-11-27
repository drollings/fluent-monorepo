//! Deterministic comment detectors with zero model involvement:
//! doc extraction per language, dead references, signature drift,
//! TODO aging, duplication via content simhash, template placeholders,
//! and the hand-labeled corpus. Pure over live bytes and recorded
//! hashes; nothing persists and nothing steers here.

use std::collections::{BTreeMap, BTreeSet};

/// One doc comment attached to a symbol: path, symbol, span start,
/// and the stripped prose (comment markers removed, order kept).
/// `doc_start`/`doc_end` are the 1-based source lines the doc covers
/// (line runs above the item plus, for Python, the leading `"""`
/// block); `from_docstring` marks quote-block content, whose
/// quote/indent surgery stays deferred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocComment {
    /// Workspace-relative owning file.
    pub path: String,
    /// Definition the prose documents.
    pub symbol: String,
    /// 1-based line the definition starts on.
    pub start_line: u32,
    /// Stripped doc text, one line per source line.
    pub text: String,
    /// 1-based first source line covered by this doc.
    pub doc_start: u32,
    /// 1-based last source line covered by this doc.
    pub doc_end: u32,
    /// Whether any text came from a `"""` block.
    pub from_docstring: bool,
}

/// Index doc text by (symbol, start line): one home for the
/// attach rule so receipts (`doc_hash`) and the index (`doc`
/// column) can never disagree about which prose documents what.
/// First definition wins on duplicate spans, mirroring lookup.
#[must_use]
pub fn docs_by_symbol(docs: &[DocComment]) -> BTreeMap<(&str, u32), &str> {
    let mut by_symbol = BTreeMap::new();
    for doc in docs {
        by_symbol
            .entry((doc.symbol.as_str(), doc.start_line))
            .or_insert(doc.text.as_str());
    }
    by_symbol
}

/// Content hash of one doc text: the receipt-grade fingerprint the
/// drift detector compares. Whitespace-normalized, never a verdict.
#[must_use]
pub fn doc_hash(text: &str) -> String {
    common_core::hash::blake3_hex(text.as_bytes())
}

/// Attach doc runs to symbols: Rust `///` runs directly above the
/// item, Python `#` runs above plus the leading `"""` docstring.
/// Anything else (blank line, code, other markers) ends the run.
#[must_use]
pub fn extract_doc_comments(
    path: &str,
    text: &str,
    symbols: &[crate::extract::CodeSymbol],
) -> Vec<DocComment> {
    let lines: Vec<&str> = text.lines().collect();
    let is_py = path.ends_with(".py");
    let mut by_start: BTreeMap<u32, &crate::extract::CodeSymbol> = BTreeMap::new();
    for symbol in symbols {
        by_start.entry(symbol.start_line).or_insert(symbol);
    }
    let mut docs = Vec::new();
    for symbol in by_start.values() {
        let mut prose: Vec<String> = Vec::new();
        let mut run_top: Option<usize> = None;
        if symbol.start_line >= 2 {
            let mut above: Vec<String> = Vec::new();
            let mut index = symbol.start_line as usize - 2;
            loop {
                let stripped = lines[index].trim_start();
                let body = if !is_py && stripped.starts_with("///") {
                    Some(stripped[3..].trim_start().to_string())
                } else if is_py && stripped.starts_with('#') {
                    Some(stripped[1..].trim_start().to_string())
                } else {
                    None
                };
                match body {
                    Some(line) => {
                        above.push(line);
                        run_top = Some(index);
                    }
                    None => break,
                }
                if index == 0 {
                    break;
                }
                index -= 1;
            }
            above.reverse();
            prose.extend(above);
        }
        let mut from_docstring = false;
        let mut docstring_span: Option<(u32, u32)> = None;
        if is_py {
            let (ds_lines, ds_extent) = leading_docstring(&lines, symbol.start_line as usize);
            from_docstring = !ds_lines.is_empty();
            docstring_span = ds_extent.map(|(start, end)| (start as u32 + 1, end as u32 + 1));
            prose.extend(ds_lines);
        }
        if !prose.is_empty() {
            let run_span = run_top.map(|top| (top as u32 + 1, symbol.start_line - 1));
            let (doc_start, doc_end) = match (run_span, docstring_span) {
                (Some((run_start, _)), Some((ds_start, ds_end))) => {
                    (run_start.min(ds_start), ds_end.max(symbol.start_line - 1))
                }
                (Some((run_start, run_end)), None) => (run_start, run_end),
                (None, Some((ds_start, ds_end))) => (ds_start, ds_end),
                (None, None) => (symbol.start_line, symbol.start_line),
            };
            docs.push(DocComment {
                path: path.to_string(),
                symbol: symbol.name.clone(),
                start_line: symbol.start_line,
                text: prose.join("\n"),
                doc_start,
                doc_end,
                from_docstring,
            });
        }
    }
    docs
}

/// First-statement `"""`/`'''` block at or after a 1-based line:
/// the Python docstring convention, quotes stripped. Returns the
/// lines plus the 0-based inclusive extent of the quotes block
/// (for edit ranges; text is byte-identical to before).
fn leading_docstring(lines: &[&str], start_line: usize) -> (Vec<String>, Option<(usize, usize)>) {
    let mut out = Vec::new();
    let mut index = start_line;
    while index < lines.len() {
        let stripped = lines[index].trim();
        if stripped.is_empty() {
            index += 1;
            continue;
        }
        for quote in ["\"\"\"", "'''"] {
            if let Some(body) = stripped.strip_prefix(quote) {
                if let Some(end) = body.find(quote) {
                    out.push(body[..end].to_string());
                } else {
                    out.push(body.to_string());
                    let mut end_index = index;
                    for (offset, follow) in lines.iter().enumerate().skip(index + 1) {
                        end_index = offset;
                        if let Some(end) = follow.find(quote) {
                            out.push(follow[..end].trim().to_string());
                            break;
                        }
                        out.push(follow.trim().to_string());
                    }
                    return (out, Some((index, end_index)));
                }
                return (out, Some((index, index)));
            }
        }
        return (out, None);
    }
    (out, None)
}

/// Code-reference shapes in prose: backticked spans, `a::b` paths,
/// call shapes, snake_case, and camelCase. Bare Titlecase/ALLCAPS
/// words are prose until adorned — prose-heavy docs never fire.
/// Backticked pieces carry their adornment: the backticks are the
/// shape even when the word inside looks like prose.
fn ref_candidates(doc: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut rest = doc;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        match after.find('`') {
            Some(close) => {
                out.extend(
                    after[..close]
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .filter(|piece| !piece.is_empty())
                        .map(|piece| (piece.to_string(), true)),
                );
                rest = &after[close + 1..];
            }
            None => break,
        }
    }
    for token in doc.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| ".,;:!?\"'[]{}".contains(c));
        if let Some(name) = trimmed.strip_suffix("()") {
            if !name.is_empty() {
                out.push((name.to_string(), true));
            }
            continue;
        }
        for piece in trimmed
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != ':')
            .filter(|piece| !piece.is_empty())
        {
            out.push((piece.to_string(), false));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Whether one piece is shaped like code: qualified, snaked,
/// or camel — never a bare prose word in any capitalization.
fn is_code_shape(piece: &str) -> bool {
    if piece.is_empty() {
        return false;
    }
    if piece.contains("::") {
        return true;
    }
    if piece.contains('_') {
        return piece.chars().any(|c| c.is_ascii_alphabetic());
    }
    let mut chars = piece.chars();
    let first_lower = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    first_lower && piece.chars().any(|c| c.is_ascii_uppercase())
}

/// Names referenced by a doc that no known symbol (or its lemma
/// forms) can satisfy. Conservative: unadorned prose is never a
/// reference, so controls stay silent by construction.
#[must_use]
pub fn dead_refs(doc: &str, known: &BTreeSet<String>) -> Vec<String> {
    let known_expanded: BTreeSet<String> = known
        .iter()
        .flat_map(|name| crate::lemma::expanded_terms(name))
        .collect();
    let mut dead = BTreeSet::new();
    for (candidate, quoted) in ref_candidates(doc) {
        if !quoted && !is_code_shape(&candidate) {
            continue;
        }
        if candidate.contains("::") {
            let alive = candidate
                .split("::")
                .filter(|segment| !segment.is_empty())
                .any(|segment| {
                    known.contains(segment)
                        || crate::lemma::expanded_terms(segment)
                            .iter()
                            .any(|form| known.contains(form))
                });
            if !alive {
                dead.insert(candidate);
            }
            continue;
        }
        if known.contains(&candidate) {
            continue;
        }
        let covered = crate::lemma::expanded_terms(&candidate)
            .iter()
            .any(|form| known.contains(form) || known_expanded.contains(form));
        if !covered {
            dead.insert(candidate);
        }
    }
    dead.into_iter().collect()
}

/// Signature drift: the interface hash moved while the recorded doc
/// hash is present and unchanged. A missing doc hash abstains (no
/// evidence), and an updated doc clears the drift honestly.
#[must_use]
pub fn signature_drifted(
    recorded_iface: &str,
    current_iface: &str,
    recorded_doc: Option<&str>,
    current_doc: Option<&str>,
) -> bool {
    match (recorded_doc, current_doc) {
        (Some(before), Some(after)) => {
            recorded_iface != current_iface && !before.is_empty() && before == after
        }
        _ => false,
    }
}

/// One maintenance marker: tag, 1-based line, note, optional date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoMarker {
    /// 1-based line carrying the marker.
    pub line: u32,
    /// `TODO`, `FIXME`, `XXX`, `HACK`, or `TBD`.
    pub tag: String,
    /// Text after the tag (markers and date stripped).
    pub note: String,
    /// Explicit `YYYY-MM-DD` when the marker carries one.
    pub date: Option<String>,
}

/// Maintenance markers in any text: first tag-like token per line
/// wins, so prose mentioning several tags still yields one marker.
#[must_use]
pub fn todo_markers(text: &str) -> Vec<TodoMarker> {
    const TAGS: [&str; 5] = ["TODO", "FIXME", "XXX", "HACK", "TBD"];
    let mut markers = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let upper = line.to_uppercase();
        let mut found: Option<(usize, &str)> = None;
        for tag in TAGS {
            if let Some(at) = upper.find(tag) {
                let before = upper[..at].chars().next_back();
                let after = upper[at + tag.len()..].chars().next();
                let bounded = before.is_none_or(|c| !c.is_ascii_alphanumeric())
                    && after.is_none_or(|c| !c.is_ascii_alphanumeric());
                if bounded && found.is_none_or(|(prev, _)| at < prev) {
                    found = Some((at, tag));
                }
            }
        }
        if let Some((at, tag)) = found {
            let after_tag: String = line[at + tag.len()..]
                .trim_start_matches(|c: char| c == ':' || c == '(' || c.is_whitespace())
                .trim_end()
                .to_string();
            let mut note = after_tag.clone();
            if let Some(date) = extract_ymd(&after_tag) {
                note = after_tag[after_tag.find(&date).unwrap_or(0) + date.len()..]
                    .trim_start_matches(|c: char| c == ')' || c == ':' || c.is_whitespace())
                    .to_string();
                markers.push(TodoMarker {
                    line: index as u32 + 1,
                    tag: tag.to_string(),
                    note,
                    date: Some(date),
                });
                continue;
            }
            markers.push(TodoMarker {
                line: index as u32 + 1,
                tag: tag.to_string(),
                note,
                date: None,
            });
        }
    }
    markers
}

/// First `YYYY-MM-DD` in a string, sanity-ranged to real dates.
fn extract_ymd(note: &str) -> Option<String> {
    let bytes = note.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for start in 0..=bytes.len() - 10 {
        let window = &bytes[start..start + 10];
        if window[4] == b'-'
            && window[7] == b'-'
            && window[..4].iter().all(u8::is_ascii_digit)
            && window[5..7].iter().all(u8::is_ascii_digit)
            && window[8..10].iter().all(u8::is_ascii_digit)
        {
            let date = &note[start..start + 10];
            if ymd_to_days(date).is_some() {
                return Some(date.to_string());
            }
        }
    }
    None
}

/// `YYYY-MM-DD` to days since the epoch (Hinnant's inverse): `None`
/// on impossible dates, so malformed markers never skew aging.
fn ymd_to_days(date: &str) -> Option<i64> {
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let adjusted = if month <= 2 { year - 1 } else { year };
    let era = adjusted.div_euclid(400);
    let yoe = adjusted - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Bar for TODO aging: markers at least this old count as
/// stale. Six months separates the hand-labeled stale cases
/// (explicit 2021 dates, undated old files) from the fresh and
/// future controls — calibrated in M23, shared by scoring.
pub const STALE_TODO_DAYS: i64 = 180;

/// Age of one marker in days: its explicit date wins, else the
/// file's age. All inputs are caller-measured days, never clocks.
#[must_use]
pub fn todo_age_days(marker_date: Option<&str>, file_age_days: i64, today_days: i64) -> i64 {
    marker_date
        .and_then(ymd_to_days)
        .map_or(file_age_days, |marked| today_days - marked)
}

/// Markers older than the bar: threshold-crossing is `>=`, so a bar
/// of zero still means "any age counts", never "nothing counts".
#[must_use]
pub fn stale_todos(
    markers: &[TodoMarker],
    file_age_days: i64,
    today_days: i64,
    threshold_days: i64,
) -> Vec<TodoMarker> {
    markers
        .iter()
        .filter(|marker| {
            todo_age_days(marker.date.as_deref(), file_age_days, today_days) >= threshold_days
        })
        .cloned()
        .collect()
}

/// 64-bit content simhash over lowercased tokens: near-identical
/// docs land within a few bits, unrelated docs sit near half.
#[must_use]
pub fn simhash64(tokens: &[&str]) -> u64 {
    let mut tallies = [0i32; 64];
    for token in tokens {
        let digest = common_core::hash::blake3_hex(token.to_lowercase().as_bytes());
        let mut word = 0u64;
        for (index, byte) in digest.as_bytes().iter().take(16).enumerate() {
            let nibble = match byte {
                b'0'..=b'9' => u64::from(byte - b'0'),
                b'a'..=b'f' => u64::from(byte - b'a') + 10,
                _ => 0,
            };
            word |= nibble << (index * 4);
        }
        for (bit, tally) in tallies.iter_mut().enumerate() {
            if word & (1 << bit) != 0 {
                *tally += 1;
            } else {
                *tally -= 1;
            }
        }
    }
    let mut hash = 0u64;
    for (bit, tally) in tallies.iter().enumerate() {
        if *tally > 0 {
            hash |= 1 << bit;
        }
    }
    hash
}

/// Bit distance between two simhashes.
#[must_use]
pub fn hamming(first: u64, second: u64) -> u32 {
    (first ^ second).count_ones()
}

/// Near-duplicate doc pairs by index: byte-identical docs hash to
/// distance zero; prose at this length sits far above small bars.
#[must_use]
pub fn near_duplicates(docs: &[&str], max_distance: u32) -> Vec<(usize, usize)> {
    let hashes: Vec<u64> = docs
        .iter()
        .map(|doc| {
            let tokens: Vec<&str> = doc.split_whitespace().collect();
            simhash64(&tokens)
        })
        .collect();
    let mut pairs = Vec::new();
    for first in 0..hashes.len() {
        for second in first + 1..hashes.len() {
            if hamming(hashes[first], hashes[second]) <= max_distance {
                pairs.push((first, second));
            }
        }
    }
    pairs
}

/// Unfilled-template placeholders: the closed table below. Benign
/// headers ("Generated by …", licenses, warnings) match nothing —
/// placeholder shapes, never provenance prose, are what fires.
#[must_use]
pub fn template_markers(text: &str) -> Vec<String> {
    const TABLE: [(&str, &str); 4] = [
        ("todo: add documentation", "TODO: add documentation"),
        ("lorem ipsum", "lorem ipsum"),
        ("xxx", "XXX"),
        ("tbd", "TBD"),
    ];
    let lowered = text.to_lowercase();
    let mut hits = BTreeSet::new();
    for (pattern, label) in TABLE {
        if lowered.contains(pattern) {
            hits.insert(label.to_string());
        }
    }
    hits.into_iter().collect()
}

/// Hand-labeled corpus verdicts: stale fires a detector now, ok
/// fires nothing, verbose is length-only and binds the later
/// calibration instead of any detector here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorpusLabel {
    /// A detector must fire on this doc.
    Stale,
    /// No detector may fire on this doc.
    Ok,
    /// Long but contentful: labeled for calibration, not detection.
    Verbose,
}

/// One labeled case: id, doc prose, the symbols it may name, label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusCase {
    /// Stable case id.
    pub id: &'static str,
    /// Doc prose under test.
    pub doc: &'static str,
    /// Symbols the prose may legitimately name.
    pub known: BTreeSet<String>,
    /// Hand label.
    pub label: CorpusLabel,
}

/// The labeled corpus: stale/ok/verbose plus the control shapes
/// exercised separately. Small on purpose — bars come later.
#[must_use]
pub fn comment_corpus() -> Vec<CorpusCase> {
    let mut corpus = Vec::new();
    let mut push = |id: &'static str, doc: &'static str, known: &[&str], label: CorpusLabel| {
        corpus.push(CorpusCase {
            id,
            doc,
            known: known.iter().map(std::string::ToString::to_string).collect(),
            label,
        });
    };
    push(
        "stale-dead-ref",
        "Calls `parse_header` then `emit_rogue`.",
        &["parse_header"],
        CorpusLabel::Stale,
    );
    push(
        "stale-dead-call",
        "Refresh with refresh_cache() before serving.",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-dead-quoted",
        "See `OldParser` for the legacy path.",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-placeholder",
        "TODO: add documentation for this function",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-template-xxx",
        "XXX: remove this hack before release",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-template-tbd",
        "TBD: decide the retry policy",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-todo",
        "FIXME(2021-03-04): drop the legacy path",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-todo-undated",
        "TODO: revisit the cache layer",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-dead-missing-mod",
        "See `pipeline::run` for details.",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-dead-verb",
        "Call fetch_all() twice.",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-lorem",
        "Lorem ipsum dolor sit amet",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-todo-old-file",
        "TODO: clean up the temp dir",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "stale-todo-explicit-2",
        "HACK(2019-05-01): remove workaround",
        &[],
        CorpusLabel::Stale,
    );
    push(
        "ok-plain",
        "Loads the file from disk.",
        &[],
        CorpusLabel::Ok,
    );
    push(
        "ok-grounded",
        "Calls `parse_header` after validation.",
        &["parse_header"],
        CorpusLabel::Ok,
    );
    push(
        "ok-prose",
        "Returns the row count; empty input yields zero.",
        &[],
        CorpusLabel::Ok,
    );
    push(
        "ok-grounded-multi",
        "Collects into a `Vec`.",
        &["Vec"],
        CorpusLabel::Ok,
    );
    push(
        "ok-todo-fresh",
        "TODO: revisit this tomorrow",
        &[],
        CorpusLabel::Ok,
    );
    push(
        "ok-todo-future",
        "FIXME(2099-01-01): far-future cleanup",
        &[],
        CorpusLabel::Ok,
    );
    push(
        "ok-parens",
        "Returns (ok, err) tuples.",
        &[],
        CorpusLabel::Ok,
    );
    push(
        "ok-quoted-covered",
        "Emits `Row` records.",
        &["Row"],
        CorpusLabel::Ok,
    );
    push(
        "verbose-config",
        "Parses the configuration file at startup. The configuration \
         controls timeouts, retries, and logging. Invalid configuration \
         fails fast with a clear message.",
        &[],
        CorpusLabel::Verbose,
    );
    for (id, doc) in [
        (
            "verbose-loader",
            "Loads the file from disk and returns its contents. The contents \
             are returned as a string. Callers receive the string contents of \
             the file that was loaded from disk.",
        ),
        (
            "verbose-parser",
            "Parses the header row of the input. The header row is the first \
             row, and parsing it yields the column names. Column names come \
             from the parsed header row of the input.",
        ),
    ] {
        corpus.push(CorpusCase {
            id,
            doc,
            known: BTreeSet::new(),
            label: CorpusLabel::Verbose,
        });
    }
    corpus
}
