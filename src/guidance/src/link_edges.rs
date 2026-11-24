//! Doc link graph: workspace-relative markdown links resolved to live
//! chunk anchors. The README-down traversal the orientation plane was
//! missing: every verified edge names a chunk that exists now, and
//! drifted, missing, or excluded targets become labelled gaps, never
//! edges. The manifest is derived state with its own version marker;
//! a stale or skewed manifest loads as absent (fail-open — recall
//! works without links, never from them).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

/// Manifest filename inside the guidance dir.
pub const LINK_EDGES_FILE: &str = "link_edges.json";

/// Manifest schema version: a mismatch rebuilds, never misreads.
pub const LINK_MANIFEST_VERSION: u32 = 2;

/// One inline markdown link target plus its optional `#anchor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocLink {
    /// Raw link target (`VISION.md`, `../router/VISION.md`).
    pub target: String,
    /// Optional `#anchor` suffix.
    pub anchor: Option<String>,
}

/// Extract inline `[text](target)` links from one text. Images
/// (`![…](…)`), external URLs, and fragment-only links never enter
/// the graph. Unclosed shapes stop the scan.
#[must_use]
pub fn extract_markdown_links(text: &str) -> Vec<DocLink> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(open) = text[i..].find('[') else {
            break;
        };
        let open = i + open;
        // Images are embeds, not navigation.
        if open > 0 && bytes[open - 1] == b'!' {
            i = open + 1;
            continue;
        }
        let Some(mid) = text[open..].find("](") else {
            i = open + 1;
            continue;
        };
        let mid = open + mid;
        let Some(close) = text[mid + 2..].find(')') else {
            break;
        };
        let close = mid + 2 + close;
        let raw = text[mid + 2..close].trim();
        let raw = raw.split_whitespace().next().unwrap_or("");
        let raw = raw
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(raw);
        if !raw.is_empty()
            && !raw.starts_with('#')
            && !raw.contains("://")
            && !raw.starts_with("mailto:")
        {
            let (target, anchor) = match raw.split_once('#') {
                Some((target, anchor)) => (
                    target.to_string(),
                    (!anchor.is_empty()).then(|| anchor.to_string()),
                ),
                None => (raw.to_string(), None),
            };
            if !target.is_empty() {
                out.push(DocLink { target, anchor });
            }
        }
        i = close + 1;
    }
    out
}

/// Resolve one link target against the linking file to a
/// workspace-relative `.md` path. Joins relative to the linking file's
/// directory, normalizes `.`/`..` lexically (never touching the
/// filesystem, so symlinks cannot redirect it), and confines the result
/// to the workspace. Anything else reads as absent.
#[must_use]
pub fn resolve_link_target(workspace: &Path, from_rel: &str, target: &str) -> Option<String> {
    if target.starts_with('/') || !target.ends_with(".md") {
        return None;
    }
    let from_dir = Path::new(from_rel).parent().unwrap_or(Path::new(""));
    let mut stack: Vec<&str> = from_dir
        .components()
        .filter_map(|c| match c {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            piece => stack.push(piece),
        }
    }
    if stack.is_empty() {
        return None;
    }
    let rel = stack.join("/");
    let _ = workspace.join(&rel);
    Some(rel)
}

/// Wikilink resolution verdict: producer self-doubt about identity,
/// never a correctness claim. Only `Unique` navigates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WikilinkResolution {
    /// Exactly one doc carries the stem.
    Unique(String),
    /// Several docs share the stem; every candidate stays listed.
    Ambiguous { target: String, count: usize },
    /// No doc carries the stem.
    Missing(String),
}

/// Stem index over the doc tree: lowercase file stem to sorted
/// workspace-relative `.md` paths. One build per sync, shared by
/// every chunk's wikilinks — never a per-chunk walk.
#[must_use]
pub fn build_stem_index(files: &[PathBuf], workspace: &Path) -> HashMap<String, Vec<String>> {
    let mut index: HashMap<String, Vec<String>> = HashMap::new();
    let mut paths: Vec<String> = files
        .iter()
        .filter_map(|path| workspace_rel(workspace, path))
        .filter(|rel| rel.ends_with(".md"))
        .collect();
    paths.sort();
    paths.dedup();
    for rel in paths {
        let stem = Path::new(&rel)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("")
            .to_lowercase();
        if !stem.is_empty() {
            index.entry(stem).or_default().push(rel);
        }
    }
    index
}

/// Resolve one wikilink target to a doc path: last segment wins,
/// `.md` falls off, match is case-insensitive over stems.
/// Bare prose never reaches here — only `[[…]]` targets resolve.
#[must_use]
pub fn resolve_wikilink_target<S: ::std::hash::BuildHasher>(
    target: &str,
    stems: &HashMap<String, Vec<String>, S>,
) -> WikilinkResolution {
    let name = target
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim()
        .strip_suffix(".md")
        .map_or_else(
            || target.rsplit('/').next().unwrap_or("").trim().to_string(),
            str::to_string,
        )
        .to_lowercase();
    if name.is_empty() {
        return WikilinkResolution::Missing(target.to_string());
    }
    match stems.get(&name) {
        None => WikilinkResolution::Missing(target.to_string()),
        Some(paths) if paths.len() == 1 => WikilinkResolution::Unique(paths[0].clone()),
        Some(paths) => WikilinkResolution::Ambiguous {
            target: target.to_string(),
            count: paths.len(),
        },
    }
}

/// Verification verdict for one resolved link.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkStatus {
    /// Target file exists and the anchor resolves now.
    Verified,
    /// Resolved but not navigable, with the reason named.
    Gap { reason: String },
}

impl LinkStatus {
    /// True only for live verified edges.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified)
    }
}

/// One resolved doc→doc edge or labelled gap.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LinkEdge {
    /// Linking chunk id (`source_path#anchor`).
    pub from: String,
    /// Target workspace-relative doc path.
    pub to: String,
    /// Target section anchor, if the link named one.
    pub to_anchor: Option<String>,
    /// Verification verdict.
    pub status: LinkStatus,
}

/// One manifest source row: content hash behind the ambiguity window.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LinkSource {
    /// Workspace-relative doc path.
    pub path: String,
    /// Content hash at derivation time.
    pub hash: String,
}

/// Derived manifest: edges plus the source hashes that gate freshness.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LinkManifest {
    /// Schema version (`LINK_MANIFEST_VERSION`).
    pub version: u32,
    /// Resolved edges and gaps, derivation order.
    pub edges: Vec<LinkEdge>,
    /// Source hashes at derivation time.
    pub sources: Vec<LinkSource>,
}

/// Outcome of one link-edges sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSyncReport {
    /// Whether the manifest was rewritten.
    pub rederived: bool,
    /// Edge/gap rows in the manifest afterwards.
    pub edges: usize,
    /// Gap rows afterwards.
    pub gaps: usize,
}

/// Query-side index: verified outgoing edges per chunk id.
#[derive(Debug, Clone, Default)]
pub struct LinkIndex {
    by_from: std::collections::HashMap<String, Vec<LinkEdge>>,
}

impl LinkIndex {
    /// Verified outgoing edges for one chunk id.
    #[must_use]
    pub fn edges_from(&self, chunk_id: &str) -> Vec<&LinkEdge> {
        self.by_from
            .get(chunk_id)
            .map(|edges| edges.iter().filter(|e| e.status.is_verified()).collect())
            .unwrap_or_default()
    }

    /// Every stored row (verified edges plus labelled gaps), sorted by
    /// origin for deterministic tests and debugging.
    #[must_use]
    pub fn all_rows(&self) -> Vec<&LinkEdge> {
        let mut out: Vec<&LinkEdge> = self.by_from.values().flatten().collect();
        out.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
        out
    }
}

/// Manifest path inside the guidance dir.
#[must_use]
pub fn manifest_path(guidance_dir: &Path) -> PathBuf {
    guidance_dir.join(LINK_EDGES_FILE)
}

fn read_manifest(guidance_dir: &Path) -> Option<LinkManifest> {
    let bytes = std::fs::read(manifest_path(guidance_dir)).ok()?;
    let manifest: LinkManifest = serde_json::from_slice(&bytes).ok()?;
    (manifest.version == LINK_MANIFEST_VERSION).then_some(manifest)
}

fn workspace_rel(workspace: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(workspace)
        .ok()
        .map(|rel| rel.to_string_lossy().into_owned())
}

/// Manifest staleness: missing/unparseable/version-skewed reads stale;
/// otherwise a stat sweep with content-hash arbitration inside the
/// ambiguity window (same single home as the jumps manifest).
#[must_use]
pub fn manifest_stale(workspace: &Path, guidance_dir: &Path) -> bool {
    fresh_manifest(workspace, guidance_dir).is_none()
}

/// Fresh manifest in one read: `None` when missing, skewed, or
/// drifted. Single read per operation, no stat-then-reread skew.
fn fresh_manifest(workspace: &Path, guidance_dir: &Path) -> Option<LinkManifest> {
    let manifest = read_manifest(guidance_dir)?;
    let manifest_path = manifest_path(guidance_dir);
    let manifest_mtime = common_core::io::mtime(&manifest_path)?;
    let known: std::collections::HashMap<&str, &str> = manifest
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.hash.as_str()))
        .collect();
    let mut seen = HashSet::new();
    for path in crate::jumps::doc_tree_files(workspace) {
        let Some(rel) = workspace_rel(workspace, &path) else {
            continue;
        };
        seen.insert(rel.clone());
        let known_hash = known.get(rel.as_str())?;
        let Ok(doc_mtime) = std::fs::metadata(&path).and_then(|meta| meta.modified()) else {
            return None;
        };
        match crate::freshness::mtime_skew(manifest_mtime, doc_mtime) {
            crate::freshness::MtimeSkew::SourceNewer => return None,
            crate::freshness::MtimeSkew::SourceOlder => {}
            crate::freshness::MtimeSkew::Ambiguous => {
                let current = crate::diff::hash_file(&path);
                if !crate::freshness::hash_decides_fresh(
                    current.as_deref().unwrap_or(""),
                    Some(known_hash),
                ) {
                    return None;
                }
            }
        }
    }
    (seen.len() == known.len()).then_some(manifest)
}

/// Verify one resolved target: the file must read and a named anchor
/// must chunk-resolve now. Fixture and eval targets are excluded by
/// policy, symlinked escapes are confined as gaps, both recorded with
/// the reason named.
fn verify_target(workspace: &Path, to: &str, anchor: Option<&str>) -> LinkStatus {
    if crate::source_scope::is_fixture_path(to) || crate::eval::is_eval_path(to) {
        return LinkStatus::Gap {
            reason: "excluded: fixture or measurement path".to_string(),
        };
    }
    let abs = workspace.join(to);
    if abs
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return LinkStatus::Gap {
            reason: "symlink: link target escapes lexical confinement".to_string(),
        };
    }
    if let (Ok(target), Ok(root)) = (abs.canonicalize(), workspace.canonicalize()) {
        if !target.starts_with(&root) {
            return LinkStatus::Gap {
                reason: "symlink: link target escapes lexical confinement".to_string(),
            };
        }
    }
    let Ok(bytes) = std::fs::read(&abs) else {
        return LinkStatus::Gap {
            reason: "missing-file: link target has no file".to_string(),
        };
    };
    let Some(want) = anchor else {
        return LinkStatus::Verified;
    };
    let text = String::from_utf8_lossy(&bytes);
    let (chunks, _) = crate::read::doc_cards::chunk_markdown_sections(to, &text);
    if chunks.iter().any(|chunk| chunk.anchor == want) {
        return LinkStatus::Verified;
    }
    // Authors write raw headings; stored anchors are slugified.
    let slugged = slug_anchor(want);
    if chunks.iter().any(|chunk| chunk.anchor == slugged) {
        return LinkStatus::Verified;
    }
    LinkStatus::Gap {
        reason: "anchor-missing: live doc has no such section".to_string(),
    }
}

/// Slugify one raw link anchor through the shared chunker rule, so
/// `My Section` resolves to the stored `my-section`.
fn slug_anchor(anchor: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in anchor.to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Converge the manifest: skip untouched trees (no rewrite), else
/// extract every link, resolve and verify it, and atomically replace
/// the manifest.
pub fn sync_link_edges(workspace: &Path, guidance_dir: &Path) -> Result<LinkSyncReport, String> {
    if let Some(manifest) = fresh_manifest(workspace, guidance_dir) {
        let gaps = manifest
            .edges
            .iter()
            .filter(|edge| !edge.status.is_verified())
            .count();
        return Ok(LinkSyncReport {
            rederived: false,
            edges: manifest.edges.len(),
            gaps,
        });
    }
    let mut edges = Vec::new();
    let mut sources = Vec::new();
    let tree = crate::jumps::doc_tree_files(workspace);
    let stems = build_stem_index(&tree, workspace);
    for path in &tree {
        let Some(rel) = workspace_rel(workspace, path) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let (chunks, _) = crate::read::doc_cards::chunk_markdown_sections(&rel, &text);
        for chunk in &chunks {
            for link in extract_markdown_links(&chunk.text) {
                let Some(to) = resolve_link_target(workspace, &rel, &link.target) else {
                    continue;
                };
                edges.push(LinkEdge {
                    from: chunk.id.clone(),
                    to: to.clone(),
                    to_anchor: link.anchor.clone(),
                    status: verify_target(workspace, &to, link.anchor.as_deref()),
                });
            }
            // Wikilink candidates ride the shared `jumps` scanner (no
            // second scanner): fence-stripped `[[…]]` targets resolved
            // through the stem index, verified exactly like markdown
            // links. Missing and ambiguous targets are labelled gaps.
            for target in crate::jumps::chunk_wikilinks(&chunk.text) {
                match resolve_wikilink_target(&target, &stems) {
                    WikilinkResolution::Unique(to) => edges.push(LinkEdge {
                        from: chunk.id.clone(),
                        to: to.clone(),
                        to_anchor: None,
                        status: verify_target(workspace, &to, None),
                    }),
                    WikilinkResolution::Ambiguous { target, count } => edges.push(LinkEdge {
                        from: chunk.id.clone(),
                        to: target.clone(),
                        to_anchor: None,
                        status: LinkStatus::Gap {
                            reason: format!("ambiguous: {count} candidates"),
                        },
                    }),
                    WikilinkResolution::Missing(target) => edges.push(LinkEdge {
                        from: chunk.id.clone(),
                        to: target.clone(),
                        to_anchor: None,
                        status: LinkStatus::Gap {
                            reason: "missing-file: wikilink target has no file".to_string(),
                        },
                    }),
                }
            }
        }
        sources.push(LinkSource {
            path: rel,
            hash: crate::diff::hash_file_bytes(&bytes),
        });
    }
    sources.sort_by(|a, b| a.path.cmp(&b.path));
    let gaps = edges
        .iter()
        .filter(|edge| !edge.status.is_verified())
        .count();
    let count = edges.len();
    let manifest = LinkManifest {
        version: LINK_MANIFEST_VERSION,
        edges,
        sources,
    };
    std::fs::create_dir_all(guidance_dir)
        .map_err(|error| format!("cannot create {}: {error}", guidance_dir.display()))?;
    let body = serde_json::to_string(&manifest)
        .map_err(|error| format!("cannot encode links: {error}"))?;
    let tmp = manifest_path(guidance_dir).with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|error| format!("cannot stage links: {error}"))?;
    std::fs::rename(&tmp, manifest_path(guidance_dir))
        .map_err(|error| format!("cannot publish links: {error}"))?;
    Ok(LinkSyncReport {
        rederived: true,
        edges: count,
        gaps,
    })
}

/// Load the query-side index: `None` when absent or stale (fail-open —
/// navigation works without links, never from them).
#[must_use]
pub fn load_link_edges(workspace: &Path, guidance_dir: &Path) -> Option<LinkIndex> {
    let manifest = fresh_manifest(workspace, guidance_dir)?;
    let mut by_from: std::collections::HashMap<String, Vec<LinkEdge>> =
        std::collections::HashMap::new();
    for edge in manifest.edges {
        by_from.entry(edge.from.clone()).or_default().push(edge);
    }
    Some(LinkIndex { by_from })
}

#[cfg(test)]
#[path = "../tests/link_edges.rs"]
mod tests;
