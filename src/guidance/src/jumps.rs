//! Doc→code jump records: per-chunk crate attribution plus the shared
//! funnel vocabulary, derived from the doc tree. Chunking and
//! attribution compose the capability ingest's shared seams (no second
//! scanner, no second table); terms compose the query-side funnel rule
//! so the two vocabularies cannot drift. Freshness composes the single
//! home (`FreshnessGate` matrix: stat sweep first, content hash only
//! inside the ambiguity window). The manifest is derived state:
//! rebuildable, never trusted without its marker, and an unreadable or
//! stale manifest reads as absent, never as evidence.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Manifest filename inside the guidance dir.
pub const JUMPS_FILE: &str = "doc_jumps.json";

/// Manifest schema version: a mismatch rebuilds, never misreads.
pub const JUMPS_MANIFEST_VERSION: u32 = 2;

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

/// Query-side index: crate → sorted deduped funnel terms, plus the
/// crate → sorted deduped defined identifiers for exact anchoring.
#[derive(Debug, Clone, Default)]
pub struct JumpIndex {
    by_crate: HashMap<String, Vec<String>>,
    by_defines: HashMap<String, Vec<String>>,
}

impl JumpIndex {
    /// Funnel terms attributed to one crate (empty when unattributed).
    #[must_use]
    pub fn terms_for_crate(&self, crate_name: &str) -> &[String] {
        self.by_crate.get(crate_name).map_or(&[], Vec::as_slice)
    }

    /// Defined identifiers attributed to one crate (empty when none).
    #[must_use]
    pub fn defines_for_crate(&self, crate_name: &str) -> &[String] {
        self.by_defines.get(crate_name).map_or(&[], Vec::as_slice)
    }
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

/// File stem of a workspace-relative path (`ARCHITECTURE` for
/// `doc/guidance/ARCHITECTURE.md`). Empty when there is no stem.
fn file_stem_of(source_path: &str) -> Option<String> {
    std::path::Path::new(source_path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .map(str::to_string)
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

/// Document-level defines (frontmatter id plus file stem): explicit
/// document identity, not prose. Shape-exempt so `ARCHITECTURE` still
/// defines; generic stems still drop.
fn doc_level_defines(names: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() || is_generic_stem(&trimmed) || out.contains(&trimmed) {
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
/// above) cards.
#[must_use]
pub fn doc_keys(
    chunk_text: &str,
    chunk_title: &str,
    doc_defines: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let visible = strip_fenced_code(chunk_text);
    let symbols = chunk_symbols(chunk_text);
    let mut defines = doc_level_defines(doc_defines.to_vec());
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
    let mut mentions = extract_wikilinks(&visible);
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
    let raw_defines: Vec<String> = frontmatter_id(text)
        .into_iter()
        .chain(file_stem_of(source_path))
        .collect();
    let doc_defines = doc_level_defines(raw_defines);
    chunks
        .into_iter()
        .map(|chunk| {
            let terms = crate::query::funnel::significant_terms(&chunk.text);
            let (symbols, defines, mentions) = doc_keys(&chunk.text, &chunk.title, &doc_defines);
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
/// recall works without jumps, never from them).
#[must_use]
pub fn load_jump_index(workspace: &Path, guidance_dir: &Path) -> Option<JumpIndex> {
    if manifest_stale(workspace, guidance_dir) {
        return None;
    }
    let manifest = read_manifest(guidance_dir)?;
    let mut by_crate: HashMap<String, std::collections::BTreeSet<String>> = HashMap::new();
    let mut by_defines: HashMap<String, std::collections::BTreeSet<String>> = HashMap::new();
    for jump in &manifest.jumps {
        let entry = by_crate.entry(jump.crate_name.clone()).or_default();
        entry.extend(jump.terms.iter().cloned());
        let defines = by_defines.entry(jump.crate_name.clone()).or_default();
        defines.extend(jump.defines.iter().cloned());
    }
    let by_crate: BTreeMap<String, Vec<String>> = by_crate
        .into_iter()
        .map(|(crate_name, terms)| (crate_name, terms.into_iter().collect()))
        .collect();
    let by_defines: BTreeMap<String, Vec<String>> = by_defines
        .into_iter()
        .map(|(crate_name, defines)| (crate_name, defines.into_iter().collect()))
        .collect();
    Some(JumpIndex {
        by_crate: by_crate.into_iter().collect(),
        by_defines: by_defines.into_iter().collect(),
    })
}

#[cfg(test)]
#[path = "../tests/jumps.rs"]
mod tests;
