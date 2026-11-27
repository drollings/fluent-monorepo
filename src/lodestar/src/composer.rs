//! Pre-correlated answer composer: one response fusing symbol,
//! signature, callers/callees with verified call sites, and impact
//! radius — composed from verb, recall, and graph evidence, never
//! re-derived. Every citation is hash-verified against live bytes at
//! render: changed source is labeled stale, never served silent.
//! Missing evidence renders as gaps, never dropped.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;

/// Machine-readable answer schema version. Bumped on any field
/// addition, removal, or rename; consumers reject what they do not
/// know.
pub const ENVELOPE_SCHEMA_VERSION: u32 = 1;

/// Which axis a confidence value stands on. Producer self-doubt
/// orders and abstains; only task-value certifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum ConfidenceAxis {
    /// Rule scores and structural completeness: display only.
    ProducerOrderOnly,
    /// Fresh primary plus fresh citations: the answer holds.
    TaskCertified,
}

/// Confidence with its axis named.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Confidence {
    /// Fraction of citations verifying fresh (`0.0` with none).
    pub value: f64,
    /// Which axis the value stands on.
    pub axis: ConfidenceAxis,
}

/// Citation freshness against live bytes at render time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Freshness {
    /// Live bytes hash-match the indexed bytes.
    Fresh,
    /// Live bytes differ or vanished; the answer says so.
    Stale,
    /// Nothing verified (no citations, or no indexed hash).
    Unverified,
}

/// The defined symbol this answer is about, plus same-name
/// alternatives (collisions are listed, never top-1 guessed).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SymbolBlock {
    /// Fragment id (stable disambiguator).
    pub id: String,
    /// Owning file.
    pub path: String,
    /// Definition name.
    pub name: String,
    /// Definition kind.
    pub kind: String,
    /// 1-based span.
    pub start_line: u32,
    /// 1-based span end.
    pub end_line: u32,
    /// First line of the live span, when the bytes verify.
    pub signature: Option<String>,
    /// Docstring: always `None` until the comment phase owns docs.
    pub doc: Option<String>,
}

/// One caller with its verified call site.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CallerCite {
    /// Calling file.
    pub caller_file: String,
    /// Enclosing symbol, if any.
    pub caller: Option<String>,
    /// 1-based verified call line.
    pub line: u32,
}

/// One outgoing call with its verified call site.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CalleeCite {
    /// Calling file.
    pub caller_file: String,
    /// 1-based verified call line.
    pub line: u32,
    /// Callee text as written.
    pub raw: String,
    /// Normalized callee name.
    pub callee: String,
}

/// Impact radius: callers plus file dependents.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ImpactBlock {
    /// Files calling into the subject.
    pub caller_files: Vec<String>,
    /// Files transitively importing the subject's file.
    pub file_dependents: Vec<String>,
}

/// One verified citation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Citation {
    /// Cited file.
    pub path: String,
    /// Cited symbol or callee.
    pub name: String,
    /// 1-based cited line.
    pub line: u32,
    /// Freshness at render.
    pub freshness: Freshness,
}

/// The composed answer: one additive envelope.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Answer {
    /// Envelope schema version.
    pub schema_version: u32,
    /// Classified intent.
    pub intent: super::intent::Intent,
    /// Serving rung that produced the evidence, if any.
    pub rung: Option<super::recall::Rung>,
    /// Confidence with its axis named.
    pub confidence: Confidence,
    /// Primary definition, if any.
    pub symbol: Option<SymbolBlock>,
    /// Same-name alternatives (disambiguation, not guesses).
    pub alternatives: Vec<SymbolBlock>,
    /// Callers with verified lines.
    pub callers: Vec<CallerCite>,
    /// Outgoing calls with verified lines.
    pub callees: Vec<CalleeCite>,
    /// Impact radius.
    pub impact: ImpactBlock,
    /// Verified citations in render order.
    pub citations: Vec<Citation>,
    /// Honest gaps (no definition, no callers, stale bytes, no docs).
    pub gaps: Vec<String>,
    /// Worst citation freshness.
    pub freshness: Freshness,
    /// How the answer was resolved.
    pub resolution: String,
}

/// Composer input: pre-correlated evidence plus the indexed hashes
/// and the live tree root for last-mile verification. The composer
/// reads live bytes for verification only — never to re-derive.
pub struct ComposerInput<'a> {
    /// The asked question.
    pub query: &'a str,
    /// Classified intent.
    pub intent: super::intent::Intent,
    /// Firing recall rung, if any.
    pub rung: Option<super::recall::Rung>,
    /// Rungs the ladder attempted (names the abstention when empty).
    pub attempted: Vec<super::recall::Rung>,
    /// Same-name definitions in rank order.
    pub symbols: Vec<super::verbs::SymbolHit>,
    /// Callers of the subject.
    pub callers: Vec<super::verbs::CallerHit>,
    /// Outgoing calls of the subject.
    pub callees: Vec<super::verbs::CalleeHit>,
    /// Impact radius.
    pub dependents: super::resolve::Dependents,
    /// Indexed content hashes by path.
    pub file_hashes: &'a HashMap<String, String>,
    /// Live tree root.
    pub root: &'a Path,
    /// Ranked dropped candidates for near-miss gaps, pre-ranked by the
    /// caller via `gate::rank_dropped`, rendered never served. Empty
    /// unless the gate emptied a strict-surface set.
    pub dropped_candidates: Vec<String>,
}

/// Verify one file against its indexed hash: fresh when the live
/// bytes match, stale when they differ or vanished, unverified when
/// no indexed hash exists. Public so serving paths verify the same
/// way the composer does — one rule, never two.
#[must_use]
pub fn verify_file<S: std::hash::BuildHasher>(
    root: &Path,
    path: &str,
    indexed: &HashMap<String, String, S>,
) -> (Freshness, Option<String>) {
    let Some(expected) = indexed.get(path) else {
        return (Freshness::Unverified, None);
    };
    // Containment: symlinks and `..` must never route reads outside
    // the synced root; escapes fail closed exactly like vanished files.
    let home = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let Ok(full) = root.join(path).canonicalize() else {
        return (Freshness::Stale, None);
    };
    if !full.starts_with(&home) {
        return (Freshness::Stale, None);
    }
    let Ok(bytes) = std::fs::read(&full) else {
        return (Freshness::Stale, None);
    };
    if &common_core::hash::blake3_hex(&bytes) == expected {
        (
            Freshness::Fresh,
            String::from_utf8_lossy(&bytes).into_owned().into(),
        )
    } else {
        (Freshness::Stale, None)
    }
}

fn worst_of(freshness: &[Freshness]) -> Freshness {
    if freshness.is_empty() {
        return Freshness::Unverified;
    }
    if freshness.contains(&Freshness::Stale) {
        return Freshness::Stale;
    }
    if freshness.iter().all(|f| *f == Freshness::Fresh) {
        return Freshness::Fresh;
    }
    Freshness::Unverified
}

/// Compose one answer from pre-correlated evidence. Pure assembly
/// plus live-byte verification: symbol blocks, caller/callee cites
/// with lines, impact radius, verified citations, and explicit gaps
/// for everything missing — including docstrings, which stay gaps
/// until the comment phase owns them.
#[must_use]
pub fn compose(input: ComposerInput) -> Answer {
    let mut gaps = Vec::new();
    let mut citations = Vec::new();
    let mut freshness_marks = Vec::new();

    let mut symbols = input.symbols.into_iter();
    let primary = symbols.next().map(|hit| {
        let (freshness, text) = verify_file(input.root, &hit.path, input.file_hashes);
        freshness_marks.push(freshness);
        let mut lines = BTreeMap::new();
        if let Some(text) = text {
            for (index, line) in text.lines().enumerate() {
                lines.insert(index as u32 + 1, line.to_string());
            }
        }
        let signature = lines.get(&hit.start_line).cloned();
        citations.push(Citation {
            path: hit.path.clone(),
            name: hit.name.clone(),
            line: hit.start_line,
            freshness,
        });
        SymbolBlock {
            id: hit.id,
            path: hit.path,
            name: hit.name,
            kind: hit.kind,
            start_line: hit.start_line,
            end_line: hit.end_line,
            signature,
            doc: None,
        }
    });
    let alternatives: Vec<SymbolBlock> = symbols
        .map(|hit| {
            let (freshness, _) = verify_file(input.root, &hit.path, input.file_hashes);
            freshness_marks.push(freshness);
            citations.push(Citation {
                path: hit.path.clone(),
                name: hit.name.clone(),
                line: hit.start_line,
                freshness,
            });
            SymbolBlock {
                id: hit.id,
                path: hit.path,
                name: hit.name,
                kind: hit.kind,
                start_line: hit.start_line,
                end_line: hit.end_line,
                signature: None,
                doc: None,
            }
        })
        .collect();

    if primary.is_none() {
        gaps.push(format!(
            "no definition found for {} ({})",
            input.query,
            super::gate::no_match_reason(&input.attempted)
        ));
    }
    for candidate in &input.dropped_candidates {
        gaps.push(format!("dropped-never-served: {candidate}"));
    }
    if !alternatives.is_empty() {
        gaps.push(format!(
            "ambiguous: {} definitions share the name {} — pick from alternatives, never served top-1",
            alternatives.len() + 1,
            input.query
        ));
    }
    gaps.push("no docstring recorded (comment phase owns docs)".to_string());

    let mut callers = Vec::new();
    for caller in input.callers {
        let (freshness, _) = verify_file(input.root, &caller.caller_file, input.file_hashes);
        freshness_marks.push(freshness);
        if freshness == Freshness::Stale {
            gaps.push(format!("stale caller evidence: {}", caller.caller_file));
        }
        citations.push(Citation {
            path: caller.caller_file.clone(),
            name: caller.callee.clone(),
            line: caller.line,
            freshness,
        });
        callers.push(CallerCite {
            caller_file: caller.caller_file,
            caller: caller.caller,
            line: caller.line,
        });
    }
    if callers.is_empty() {
        gaps.push(format!("no callers recorded for {}", input.query));
    }

    let mut callees = Vec::new();
    for callee in input.callees {
        let (freshness, _) = verify_file(input.root, &callee.caller_file, input.file_hashes);
        freshness_marks.push(freshness);
        if freshness == Freshness::Stale {
            gaps.push(format!("stale callee evidence: {}", callee.caller_file));
        }
        citations.push(Citation {
            path: callee.caller_file.clone(),
            name: callee.callee.clone(),
            line: callee.line,
            freshness,
        });
        callees.push(CalleeCite {
            caller_file: callee.caller_file,
            line: callee.line,
            raw: callee.raw,
            callee: callee.callee,
        });
    }
    if callees.is_empty() {
        gaps.push(format!("no outgoing calls recorded for {}", input.query));
    }

    let freshness = worst_of(&freshness_marks);
    let fresh = freshness_marks
        .iter()
        .filter(|mark| **mark == Freshness::Fresh)
        .count();
    let total = freshness_marks.len();
    let (confidence, axis) = if primary.is_some() && freshness == Freshness::Fresh && total > 0 {
        (
            f64::from(fresh as u32) / f64::from(total as u32),
            ConfidenceAxis::TaskCertified,
        )
    } else {
        (
            if total == 0 {
                0.0
            } else {
                f64::from(fresh as u32) / f64::from(total as u32)
            },
            ConfidenceAxis::ProducerOrderOnly,
        )
    };
    let route = match input.rung {
        Some(super::recall::Rung::Precise) => "exact",
        Some(super::recall::Rung::Phrase) => "fts",
        Some(super::recall::Rung::Doc) => "doc",
        Some(super::recall::Rung::Vector) => "vector",
        Some(super::recall::Rung::Verbs) => "verbs",
        None => "abstain",
    };
    Answer {
        schema_version: ENVELOPE_SCHEMA_VERSION,
        intent: input.intent,
        rung: input.rung,
        confidence: Confidence {
            value: confidence,
            axis,
        },
        symbol: primary,
        alternatives,
        callers,
        callees,
        impact: ImpactBlock {
            caller_files: input.dependents.caller_files,
            file_dependents: input.dependents.file_dependents,
        },
        citations,
        gaps,
        freshness,
        resolution: format!("{} via {route} (intent: {:?})", input.query, input.intent),
    }
}
