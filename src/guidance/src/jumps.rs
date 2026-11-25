//! Doc→code jump records: per-chunk crate attribution plus the shared
//! funnel vocabulary, derived from the doc tree. Chunking and
//! attribution compose the capability ingest's shared seams (no second
//! scanner, no second table); terms compose the query-side funnel rule
//! so the two vocabularies cannot drift. Freshness composes the single
//! home (`FreshnessGate` matrix: stat sweep first, content hash only
//! inside the ambiguity window). The manifest is derived state:
//! rebuildable, never trusted without its marker, and an unreadable or
//! stale manifest reads as absent, never as evidence.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Manifest filename inside the guidance dir.
pub const JUMPS_FILE: &str = "doc_jumps.json";

/// Manifest schema version: a mismatch rebuilds, never misreads.
pub const JUMPS_MANIFEST_VERSION: u32 = 4;

/// Longest phrase list per chunk: heading pairs first, then adjacent
/// significant-term bigrams, first-seen. Phrases match queries with
/// high accuracy (joint rarity); unigrams match everything.
pub const JUMP_PHRASE_CAP: usize = 12;

/// Longest distinctive-key rollup per crate: identifiers plus rare
/// phrases, rarity-ordered. Replaces the 96-cap alphabetical union
/// that kept generic a-words and cut late-alphabet distinctive terms.
pub const CRATE_KEY_CAP: usize = 24;

/// Per-file read cap, mirroring the explain doc walk.
pub const JUMP_MAX_FILE_BYTES: u64 = 100_000;

/// One jump: a doc chunk, its owning crate, its funnel terms, and its
/// identifier record (symbols plus ranked defines and mentions).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JumpRecord {
    /// Chunk identity (`source_path#anchor`).
    pub chunk_id: String,
    /// Workspace-relative doc path.
    pub source_path: String,
    /// Section anchor within the doc.
    pub anchor: String,
    /// Owning crate from the shared table (`unknown` fallback).
    pub crate_name: String,
    /// Doc domain from the shared decomposition.
    pub domain: String,
    /// Funnel terms of the chunk text (shared query vocabulary).
    /// Diagnostics only: the query-side index reads defines, symbols,
    /// and phrases — never this list — so generic unigrams cannot
    /// flood crate matching.
    pub terms: Vec<String>,
    /// Identifier-shaped symbols in the chunk (prose excluded).
    #[serde(default)]
    pub symbols: Vec<String>,
    /// Defined identifiers: explicit markers win, then frontmatter id,
    /// then file stem, then the heading-first identifier. Fenced code
    /// never defines.
    #[serde(default)]
    pub defines: Vec<String>,
    /// Mentioned identifiers: wikilink targets plus identifier-shaped
    /// symbols not defined in this chunk.
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Rare phrases of the chunk: heading pairs first, then adjacent
    /// significant-term bigrams. The searchable phrase tier beside
    /// identifiers (P1); absent on pre-v4 manifests (defaulted, and
    /// the version skew rebuilds them).
    #[serde(default)]
    pub phrases: Vec<String>,
}

/// One manifest source row: content hash behind the ambiguity window.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JumpSource {
    /// Workspace-relative doc path.
    pub path: String,
    /// Content hash at derivation time.
    pub hash: String,
}

/// Derived manifest: jumps plus the source hashes that gate freshness.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JumpManifest {
    /// Schema version (`JUMPS_MANIFEST_VERSION`).
    pub version: u32,
    /// Jump records, derivation order.
    pub jumps: Vec<JumpRecord>,
    /// Source hashes at derivation time.
    pub sources: Vec<JumpSource>,
}

/// Outcome of one jumps sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpSyncReport {
    /// Whether the manifest was rewritten.
    pub rederived: bool,
    /// Chunk count in the manifest afterwards.
    pub chunks: usize,
}

/// Query-side index: crate → rarity-ordered distinctive keys
/// (identifiers plus rare phrases, never generic unigrams), crate →
/// defined identifiers for exact anchoring, and chunk → posting for
/// per-chunk attribution.
#[derive(Debug, Clone, Default)]
pub struct JumpIndex {
    keys: HashMap<String, Vec<String>>,
    defines: HashMap<String, Vec<String>>,
    chunks: HashMap<String, ChunkPosting>,
}

/// Per-chunk posting: the owning crate plus the chunk's own
/// distinctive keys (defines, then symbols, then phrases). The P2
/// match target: queries meet chunks, crates follow the chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkPosting {
    /// Owning crate from the shared attribution table.
    pub crate_name: String,
    /// Chunk keys, exactness-priority order, capped.
    pub keys: Vec<String>,
}

impl JumpIndex {
    /// Distinctive keys attributed to one crate: identifiers plus rare
    /// phrases, rarest first, capped at `CRATE_KEY_CAP` (empty when
    /// unattributed). Replaces the funnel-terms union.
    #[must_use]
    pub fn keys_for_crate(&self, crate_name: &str) -> &[String] {
        self.keys.get(crate_name).map_or(&[], Vec::as_slice)
    }

    /// Defined identifiers attributed to one crate (empty when none).
    #[must_use]
    pub fn defines_for_crate(&self, crate_name: &str) -> &[String] {
        self.defines.get(crate_name).map_or(&[], Vec::as_slice)
    }

    /// Per-chunk posting by chunk id (absent for unknown ids).
    #[must_use]
    pub fn chunk_posting(&self, chunk_id: &str) -> Option<&ChunkPosting> {
        self.chunks.get(chunk_id)
    }
}

/// Exactness tier of one distinctive key: identifiers outrank rare
/// unigrams outrank phrases at equal rarity (P3 doctrine: exact
/// evidence is the highest-precision tier).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum KeyTier {
    Define = 0,
    Symbol = 1,
    Unigram = 2,
    Phrase = 3,
}

/// Rarity cutoff: keys documented in more than `max(1, N/20)` chunks
/// are corpus-generic and never stored. Provisional: the revisit
/// trigger is a >=50-label term-lead audit, which may move it only
/// with the audit as evidence.
fn crate_key_df_cutoff(total_chunks: usize) -> usize {
    (total_chunks / 20).max(1)
}

/// Display/lowered/tier triples of one chunk: defines and symbols
/// always (validated navigable anchors), rare unigrams (term
/// document-frequency at or under the cutoff), and phrases (kept or
/// cut later by their own key frequency — a generic-generic pair
/// like "model never" dies on its own rarity).
fn chunk_candidate_keys(
    jump: &JumpRecord,
    term_frequencies: &HashMap<String, usize>,
    cutoff: usize,
) -> Vec<(String, String, KeyTier)> {
    let mut out: Vec<(String, String, KeyTier)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |display: &str, tier: KeyTier, out: &mut Vec<(String, String, KeyTier)>| {
        let lowered = display.to_lowercase();
        if seen.insert((lowered.clone(), tier)) {
            out.push((display.to_string(), lowered, tier));
        }
    };
    for key in &jump.defines {
        push(key, KeyTier::Define, &mut out);
    }
    for key in &jump.symbols {
        push(key, KeyTier::Symbol, &mut out);
    }
    for term in &jump.terms {
        if term_frequencies.get(term).copied().unwrap_or(0) <= cutoff {
            push(term, KeyTier::Unigram, &mut out);
        }
    }
    for phrase in &jump.phrases {
        push(phrase, KeyTier::Phrase, &mut out);
    }
    out
}

/// Document frequencies of display-lowered keys across chunks: the
/// rarity denominator behind the crate rollup.
fn chunk_key_frequencies(
    jumps: &[JumpRecord],
    term_frequencies: &HashMap<String, usize>,
    cutoff: usize,
) -> HashMap<String, usize> {
    let mut frequencies = HashMap::new();
    for jump in jumps {
        let mut seen = std::collections::HashSet::new();
        for (_, lowered, _) in chunk_candidate_keys(jump, term_frequencies, cutoff) {
            if seen.insert(lowered.clone()) {
                *frequencies.entry(lowered).or_insert(0) += 1;
            }
        }
    }
    frequencies
}

/// Pure index build over jump records: shared by the manifest loader
/// and the attribution probe (one home, no second counter).
#[must_use]
pub fn build_jump_index(jumps: &[JumpRecord]) -> JumpIndex {
    let term_frequencies = term_doc_frequencies(jumps);
    let cutoff = crate_key_df_cutoff(jumps.len());
    let key_frequencies = chunk_key_frequencies(jumps, &term_frequencies, cutoff);
    let mut keys: HashMap<String, Vec<(String, usize, KeyTier, usize)>> = HashMap::new();
    let mut defines: HashMap<String, std::collections::BTreeSet<String>> = HashMap::new();
    let mut chunks = HashMap::new();
    for jump in jumps {
        let candidates = chunk_candidate_keys(jump, &term_frequencies, cutoff);
        for (display, lowered, tier) in &candidates {
            let df = key_frequencies.get(lowered).copied().unwrap_or(1);
            // Defines and symbols always roll up (validated anchors);
            // unigrams and phrases only when rare.
            if *tier <= KeyTier::Symbol || df <= cutoff {
                keys.entry(jump.crate_name.clone()).or_default().push((
                    display.clone(),
                    df,
                    *tier,
                    display.len(),
                ));
            }
            defines
                .entry(jump.crate_name.clone())
                .or_default()
                .extend(jump.defines.iter().cloned());
        }
        let mut posting: Vec<String> = candidates
            .into_iter()
            .filter(|(_, lowered, tier)| {
                *tier <= KeyTier::Symbol
                    || key_frequencies.get(lowered).copied().unwrap_or(1) <= cutoff
            })
            .map(|(display, _, _)| display)
            .collect();
        posting.truncate(CRATE_KEY_CAP);
        chunks.insert(
            jump.chunk_id.clone(),
            ChunkPosting {
                crate_name: jump.crate_name.clone(),
                keys: posting,
            },
        );
    }
    let by_keys: HashMap<String, Vec<String>> = keys
        .into_iter()
        .map(|(crate_name, mut scored)| {
            scored.sort_by(|left, right| {
                left.1
                    .cmp(&right.1)
                    .then_with(|| left.2.cmp(&right.2))
                    .then_with(|| left.3.cmp(&right.3))
                    .then_with(|| left.0.cmp(&right.0))
            });
            let mut seen = std::collections::HashSet::new();
            scored.retain(|(display, _, _, _)| seen.insert(display.to_lowercase()));
            scored.truncate(CRATE_KEY_CAP);
            (
                crate_name,
                scored
                    .into_iter()
                    .map(|(display, _, _, _)| display)
                    .collect(),
            )
        })
        .collect();
    let by_defines: HashMap<String, Vec<String>> = defines
        .into_iter()
        .map(|(crate_name, set)| (crate_name, set.into_iter().collect()))
        .collect();
    JumpIndex {
        keys: by_keys,
        defines: by_defines,
        chunks,
    }
}

/// One ranked candidate: the term plus its unit-interval confidence
/// that it distinctly leads to the described code. Ordinal, never a
/// calibrated probability — the `term_lead` calibration entry decides
/// what the ladder may act on.
#[derive(Debug, Clone, PartialEq)]
pub struct TermLead {
    /// Candidate term (caller casing preserved).
    pub term: String,
    /// Distinctiveness confidence in `[0, 1]`.
    pub confidence: f64,
}

/// Document frequency of every funnel term across jump chunks: the
/// rarity denominator behind distinctive-term ranking. Single home —
/// the project-map alias union reads through the ranker, never
/// through a second counter.
#[must_use]
pub fn term_doc_frequencies(jumps: &[JumpRecord]) -> HashMap<String, usize> {
    let mut frequencies = HashMap::new();
    for jump in jumps {
        let mut seen = std::collections::HashSet::new();
        for term in &jump.terms {
            if seen.insert(term.clone()) {
                *frequencies.entry(term.clone()).or_insert(0) += 1;
            }
        }
    }
    frequencies
}

/// Distinctiveness confidence that `term` leads to the code described
/// by `comment` plus `signature`. Rarity (`ln((N+1)/(df+1))`,
/// normalized to the unit interval) multiplies grounding: an exact
/// token hit in the declaration signature grounds strongest (camelCase
/// sub-tokens count — `llama` in `LlamaServer` is named, not guessed),
/// a comment hit next, absence zeros. The product is the point — a
/// corpus-generic term can never be confident even when mentioned,
/// and an unmentioned novelty can never outrank grounded rarity.
/// Token evidence follows the recall gate's rule (camelCase
/// sub-tokens, never substring). Pure and total: unknown terms read
/// maximal rarity with zero grounding (fail-open mid-table).
#[must_use]
pub fn score_term_lead<S: ::std::hash::BuildHasher>(
    term: &str,
    comment: &str,
    signature: &str,
    doc_frequencies: &HashMap<String, usize, S>,
    total_docs: usize,
) -> f64 {
    let lowered = term.to_lowercase();
    let chunks = total_docs.max(1) as f64;
    let df = doc_frequencies.get(&lowered).copied().unwrap_or(0) as f64;
    let rarity = ((chunks + 1.0) / (df + 1.0)).ln() / (chunks + 1.0).ln().max(1.0);
    let comment_tokens = crate::query::tokens::tokens_with_camel_subtokens(comment);
    let signature_tokens = crate::query::tokens::tokens_with_camel_subtokens(signature);
    let in_comment = comment_tokens.contains(&lowered);
    let in_signature = signature_tokens.contains(&lowered);
    let grounding = if in_signature && in_comment {
        1.0
    } else if in_signature {
        0.85
    } else if in_comment {
        0.55
    } else {
        0.0
    };
    (rarity * (0.25 + 0.75 * grounding)).clamp(0.0, 1.0)
}

/// Rank candidates most-distinctive-first, stable on ties
/// (first-seen wins, so the ballot order breaks silence, not noise).
/// `top_n` binds the ballot for the 10-option distribution cap.
#[must_use]
pub fn rank_term_leads<S: ::std::hash::BuildHasher>(
    candidates: &[String],
    comment: &str,
    signature: &str,
    doc_frequencies: &HashMap<String, usize, S>,
    total_docs: usize,
    top_n: usize,
) -> Vec<TermLead> {
    let mut scored: Vec<(usize, TermLead)> = candidates
        .iter()
        .enumerate()
        .map(|(index, term)| {
            let confidence = score_term_lead(term, comment, signature, doc_frequencies, total_docs);
            (
                index,
                TermLead {
                    term: term.clone(),
                    confidence,
                },
            )
        })
        .collect();
    scored.sort_by(|left, right| {
        right
            .1
            .confidence
            .partial_cmp(&left.1.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    scored
        .into_iter()
        .take(top_n)
        .map(|(_, lead)| lead)
        .collect()
}

/// Wikilink targets in one text: the target of every `[[target]]`,
/// `[[target#heading]]`, `[[target|alias]]`, and `[[a/b/target.md]]`
/// shape. Last path segment wins, `.md` falls off, empties drop.
#[must_use]
pub fn extract_wikilinks(text: &str) -> Vec<String> {
    // Case-insensitive dedup, first-seen display case preserved.
    let mut display = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut rest = text;
    while let Some(open) = rest.find("[[") {
        let inner = &rest[open + 2..];
        let Some(close) = inner.find("]]") else {
            break;
        };
        let target = inner[..close]
            .split('|')
            .next()
            .unwrap_or("")
            .split('#')
            .next()
            .unwrap_or("");
        let name = target
            .rsplit('/')
            .next()
            .unwrap_or("")
            .trim()
            .strip_suffix(".md")
            .map_or_else(
                || target.rsplit('/').next().unwrap_or("").trim().to_string(),
                str::to_string,
            );
        if !name.is_empty() && seen.insert(name.to_lowercase()) {
            display.push(name);
        }
        rest = &inner[close + 2..];
    }
    display
}

/// Text with fenced code blocks removed: identifiers inside fences are
/// examples, never definitions. Fence detection is line based; an
/// unclosed fence hides the rest of the chunk.
fn strip_fenced_code(text: &str) -> String {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if !fenced {
            out.push(line);
        }
    }
    out.join("\n")
}

/// Rare phrases of one chunk: heading pairs first, then adjacent
/// significant-term bigrams in text order, first-seen, capped at
/// `JUMP_PHRASE_CAP`. Adjacent pairs carry joint rarity (a phrase
/// matches only the chunks that name both words together); the title
/// leads because headings name the chunk's subject.
#[must_use]
pub fn chunk_phrases(title: &str, text: &str) -> Vec<String> {
    fn push_phrase(out: &mut Vec<String>, first: &str, second: &str) {
        if out.len() >= JUMP_PHRASE_CAP {
            return;
        }
        let phrase = format!("{first} {second}");
        if !out.contains(&phrase) {
            out.push(phrase);
        }
    }
    let mut out = Vec::new();
    for pair in crate::query::funnel::significant_terms(title).windows(2) {
        push_phrase(&mut out, &pair[0], &pair[1]);
    }
    for pair in crate::query::funnel::significant_terms(text).windows(2) {
        push_phrase(&mut out, &pair[0], &pair[1]);
    }
    out
}

/// Explicit `<!-- defines: A, B -->` markers in one text, strongest
/// define rank. Case preserved; empties drop.
fn marker_defines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("<!--") {
        let inner = &rest[open + 4..];
        let Some(close) = inner.find("-->") else {
            break;
        };
        let body = inner[..close].trim();
        if let Some(list) = body
            .strip_prefix("defines:")
            .or_else(|| body.strip_prefix("defines "))
        {
            for name in list.split([',', ';']) {
                let name = name.trim();
                if !name.is_empty() && !out.contains(&name.to_string()) {
                    out.push(name.to_string());
                }
            }
        }
        rest = &inner[close + 3..];
    }
    out
}

/// Frontmatter `id:` value from the leading `---` block, if any.
fn frontmatter_id(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("id:") {
            let value = value.trim().trim_matches('"').trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Document identity: the frontmatter id only, shape-checked like
/// every other define. File stems never define: a stem names the file,
/// not a navigable identifier, and one stem would claim every chunk.
fn doc_identity_defines(names: Vec<String>) -> Vec<String> {
    validated_defines(names)
}

/// First identifier-shaped token of a section title (breadcrumb tail),
/// the heading define rank. `None` for prose headings.
fn heading_define(title: &str) -> Option<String> {
    let tail = title.rsplit(" > ").next().unwrap_or(title);
    for raw in tail.split(|c: char| !c.is_alphanumeric() && c != '_' && c != ':' && c != '~') {
        if raw.is_empty() {
            continue;
        }
        if let Some(name) = crate::query::tokens::symbol_name_from_token(raw) {
            if crate::query::tokens::is_identifier_shaped(&name) {
                return Some(name);
            }
        }
    }
    None
}

/// Generic file stems that never define: every doc would otherwise
/// claim `README` in every crate it touches.
const GENERIC_STEMS: &[&str] = &["readme", "index", "overview", "guide", "guides"];

fn is_generic_stem(name: &str) -> bool {
    GENERIC_STEMS.contains(&name.to_lowercase().as_str())
}

/// Fence-stripped identifier symbols of one text, capped first-seen.
/// Shared by jumps and cards so code examples never diverge.
#[must_use]
pub fn chunk_symbols(text: &str) -> Vec<String> {
    let visible = strip_fenced_code(text);
    let mut symbols: Vec<String> = crate::query::tokens::symbol_names(&visible)
        .into_iter()
        .filter(|name| crate::query::tokens::is_identifier_shaped(name))
        .collect();
    symbols.truncate(crate::query::funnel::FUNNEL_TERM_CAP);
    symbols
}

/// Fence-stripped wikilink targets of one text, capped first-seen.
/// Shared by jumps and cards.
#[must_use]
pub fn chunk_wikilinks(text: &str) -> Vec<String> {
    let mut aliases = extract_wikilinks(&strip_fenced_code(text));
    aliases.truncate(crate::query::funnel::FUNNEL_TERM_CAP);
    aliases
}

/// Validated define names: shape-checked, generic stems dropped,
/// order-preserving dedup, capped.
fn validated_defines(names: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty()
            || !crate::query::tokens::is_identifier_shaped(&trimmed)
            || is_generic_stem(&trimmed)
            || out.contains(&trimmed)
        {
            continue;
        }
        out.push(trimmed);
        if out.len() >= crate::query::funnel::FUNNEL_TERM_CAP {
            break;
        }
    }
    out
}

/// Full key set for one chunk: symbols plus ranked defines plus
/// mentions. Single home behind jumps and (via the two helpers
/// above) cards. Defines rank: validated markers, document identity,
/// heading identifier, identifier-shaped wikilink targets — never the
/// file stem, never fenced code.
#[must_use]
pub fn doc_keys(
    chunk_text: &str,
    chunk_title: &str,
    doc_defines: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let visible = strip_fenced_code(chunk_text);
    let symbols = chunk_symbols(chunk_text);
    let mut defines = doc_identity_defines(doc_defines.to_vec());
    for name in validated_defines(marker_defines(&visible)) {
        if !defines.contains(&name) && defines.len() < crate::query::funnel::FUNNEL_TERM_CAP {
            defines.push(name);
        }
    }
    if let Some(name) = heading_define(chunk_title) {
        if !defines.contains(&name) && defines.len() < crate::query::funnel::FUNNEL_TERM_CAP {
            defines.push(name);
        }
    }
    for name in validated_defines(extract_wikilinks(&visible)) {
        if !defines.contains(&name) && defines.len() < crate::query::funnel::FUNNEL_TERM_CAP {
            defines.push(name);
        }
    }
    let mut mentions: Vec<String> = extract_wikilinks(&visible)
        .into_iter()
        .filter(|name| !defines.contains(name))
        .collect();
    for name in &symbols {
        if !defines.contains(name) && !mentions.contains(name) {
            mentions.push(name.clone());
        }
    }
    mentions.truncate(crate::query::funnel::FUNNEL_TERM_CAP);
    (symbols, defines, mentions)
}

/// Derive jump records for one doc: shared chunker, shared
/// attribution, shared funnel terms. Pure.
#[must_use]
pub fn derive_jumps_for_doc(source_path: &str, text: &str) -> Vec<JumpRecord> {
    let (chunks, _gaps) = crate::read::doc_cards::chunk_markdown_sections(source_path, text);
    let doc_defines = doc_identity_defines(frontmatter_id(text).into_iter().collect());
    chunks
        .into_iter()
        .map(|chunk| {
            let terms = crate::query::funnel::significant_terms(&chunk.text);
            let (symbols, defines, mentions) = doc_keys(&chunk.text, &chunk.title, &doc_defines);
            let phrases = chunk_phrases(&chunk.title, &chunk.text);
            JumpRecord {
                chunk_id: chunk.id,
                source_path: chunk.source_path,
                anchor: chunk.anchor,
                crate_name: chunk.crate_name,
                domain: chunk.domain,
                terms,
                symbols,
                defines,
                mentions,
                phrases,
            }
        })
        .collect()
}

/// Doc tree behind the jumps: `doc/**/*.md` plus the two workspace
/// root orientation files, sorted, size-capped per file.
#[must_use]
pub fn doc_tree_files(workspace: &Path) -> Vec<PathBuf> {
    doc_tree_files_with(workspace, Path::new("doc"), true, &[])
}

/// Doc tree with explicit config: docs dir, root docs, and source-root
/// markdown (non-test/non-fixture). Shared by jumps and doc cards.
#[must_use]
pub fn doc_tree_files_with(
    workspace: &Path,
    docs_dir: &Path,
    root_docs: bool,
    src_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let doc_dir = workspace.join(docs_dir);
    let mut stack = vec![doc_dir];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        names.sort();
        for path in names {
            // lstat, never follow: a symlinked doc dir would multiply the
            // tree into ELOOP-terminated phantom duplicates (same rule as
            // the source walker in common-core::walk).
            let real_dir = path
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_dir());
            if real_dir {
                stack.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("md")
                && std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= JUMP_MAX_FILE_BYTES)
            {
                files.push(path);
            }
        }
    }
    for src_dir in src_dirs {
        let root = if src_dir.is_absolute() {
            src_dir.clone()
        } else {
            workspace.join(src_dir)
        };
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut names: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .collect();
            names.sort();
            for path in names {
                // lstat, never follow (same rule as above).
                let real_dir = path
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.file_type().is_dir());
                if real_dir {
                    stack.push(path);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("md")
                    && std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= JUMP_MAX_FILE_BYTES)
                {
                    let rel = path
                        .strip_prefix(workspace)
                        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_default();
                    if !crate::source_scope::is_fixture_path(&rel)
                        && !crate::offload::is_test_path(&path)
                        && !crate::eval::is_eval_path(&rel)
                    {
                        files.push(path);
                    }
                }
            }
        }
    }
    if root_docs {
        for root in ["README.md", "AGENTS.md"] {
            let path = workspace.join(root);
            if path.is_file()
                && std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= JUMP_MAX_FILE_BYTES)
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Manifest path inside the guidance dir.
#[must_use]
pub fn manifest_path(guidance_dir: &Path) -> PathBuf {
    guidance_dir.join(JUMPS_FILE)
}

fn read_manifest(guidance_dir: &Path) -> Option<JumpManifest> {
    let bytes = std::fs::read(manifest_path(guidance_dir)).ok()?;
    let manifest: JumpManifest = serde_json::from_slice(&bytes).ok()?;
    (manifest.version == JUMPS_MANIFEST_VERSION).then_some(manifest)
}

fn workspace_rel(workspace: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(workspace)
        .ok()
        .map(|rel| rel.to_string_lossy().into_owned())
}

/// Manifest staleness: missing/unparseable/version-skewed reads stale;
/// otherwise a stat sweep — a doc strictly newer than the manifest
/// restales, an ambiguity-window doc restales only when its content
/// hash moved. Single home: `mtime_skew` plus `hash_decides_fresh`.
#[must_use]
pub fn manifest_stale(workspace: &Path, guidance_dir: &Path) -> bool {
    let Some(manifest) = read_manifest(guidance_dir) else {
        return true;
    };
    let manifest_path = manifest_path(guidance_dir);
    let Some(manifest_mtime) = common_core::io::mtime(&manifest_path) else {
        return true;
    };
    let known: HashMap<&str, &str> = manifest
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.hash.as_str()))
        .collect();
    let mut seen = std::collections::HashSet::new();
    for path in doc_tree_files(workspace) {
        let Some(rel) = workspace_rel(workspace, &path) else {
            continue;
        };
        seen.insert(rel.clone());
        let Some(known_hash) = known.get(rel.as_str()) else {
            return true;
        };
        let Ok(doc_mtime) = std::fs::metadata(&path).and_then(|meta| meta.modified()) else {
            return true;
        };
        match crate::freshness::mtime_skew(manifest_mtime, doc_mtime) {
            crate::freshness::MtimeSkew::SourceNewer => return true,
            crate::freshness::MtimeSkew::SourceOlder => {}
            crate::freshness::MtimeSkew::Ambiguous => {
                let current = crate::diff::hash_file(&path);
                if !crate::freshness::hash_decides_fresh(
                    current.as_deref().unwrap_or(""),
                    Some(known_hash),
                ) {
                    return true;
                }
            }
        }
    }
    seen.len() != known.len()
}

/// Converge the manifest: skip untouched trees (no rewrite), else
/// derive every chunk and atomically replace the manifest.
pub fn sync_jumps(workspace: &Path, guidance_dir: &Path) -> Result<JumpSyncReport, String> {
    if !manifest_stale(workspace, guidance_dir) {
        let chunks = read_manifest(guidance_dir).map_or(0, |manifest| manifest.jumps.len());
        return Ok(JumpSyncReport {
            rederived: false,
            chunks,
        });
    }
    let mut jumps = Vec::new();
    let mut sources = Vec::new();
    for path in doc_tree_files(workspace) {
        let Some(rel) = workspace_rel(workspace, &path) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        jumps.extend(derive_jumps_for_doc(&rel, &text));
        sources.push(JumpSource {
            path: rel,
            // Same hash the staleness check recomputes
            // (`diff::hash_file`); a mixed algorithm would restale
            // every same-second sync.
            hash: crate::diff::hash_file_bytes(&bytes),
        });
    }
    sources.sort_by(|a, b| a.path.cmp(&b.path));
    let manifest = JumpManifest {
        version: JUMPS_MANIFEST_VERSION,
        jumps,
        sources,
    };
    std::fs::create_dir_all(guidance_dir)
        .map_err(|error| format!("cannot create {}: {error}", guidance_dir.display()))?;
    let body = serde_json::to_string(&manifest)
        .map_err(|error| format!("cannot encode jumps: {error}"))?;
    let tmp = manifest_path(guidance_dir).with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|error| format!("cannot stage jumps: {error}"))?;
    std::fs::rename(&tmp, manifest_path(guidance_dir))
        .map_err(|error| format!("cannot publish jumps: {error}"))?;
    let chunks = read_manifest(guidance_dir).map_or(0, |manifest| manifest.jumps.len());
    Ok(JumpSyncReport {
        rederived: true,
        chunks,
    })
}

/// Load the query-side index: `None` when absent or stale (fail-open —
/// recall works without jumps, never from them). The build itself is
/// the pure `build_jump_index` above.
#[must_use]
pub fn load_jump_index(workspace: &Path, guidance_dir: &Path) -> Option<JumpIndex> {
    if manifest_stale(workspace, guidance_dir) {
        return None;
    }
    let manifest = read_manifest(guidance_dir)?;
    Some(build_jump_index(&manifest.jumps))
}

#[cfg(test)]
#[path = "../tests/jumps.rs"]
mod tests;
