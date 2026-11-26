//! Shared lemma normalizer: one function for query and index
//! sides, so the H-23 asymmetry (one side normalized, the other not)
//! cannot recur. It composes the spacy rule engine directly — same
//! tables, same rules, same part-of-speech values — without the
//! document pipeline around it: part of speech here is token-
//! intrinsic (punctuation, digits, case shape), never contextual, so
//! query and index sides agree bitwise by construction. A
//! differential test pins the equivalence on code-like tokens.
//!
//! What it delivers: plural and inflection convergence where the
//! engine's rules fire (files/file), exact-surface preservation
//! everywhere else, hyphen-bridged compounds on both sides. What it
//! does not deliver: the engine's own rule gaps (bare
//! reprocess/reprocessing diverge in every context — probe-pinned,
//! logged, never claimed).

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

use spacy_rs::labels::Upos;
use spacy_rs::lemmatizer::Lemmatizer;

/// Minimum lemma length: one-character code punctuation was the
/// largest single noise class in the measured policy.
const MIN_LEMMA_CHARS: usize = 2;

/// Code-meaningless words the shared English table does not cover:
/// Rust keywords plus identifiers so ubiquitous they never name a
/// subject. English stopwords reuse the shared table; this is only
/// the code half (never a second English list).
const CODE_STOPS: &[&str] = &[
    "async", "await", "const", "crate", "dyn", "else", "enum", "err", "extern", "false", "fn",
    "impl", "kind", "let", "loop", "match", "mod", "move", "mut", "none", "ok", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
];

/// Keep rule for expansion variants: long enough, alphanumeric,
/// never a stopword in either table.
pub(crate) fn keep_variant(term: &str) -> bool {
    term.chars().count() >= MIN_LEMMA_CHARS
        && term.chars().all(char::is_alphanumeric)
        && !common_core::string::STOP_WORDS.contains(term)
        && !CODE_STOPS.contains(&term)
}

/// Part of speech from token shape alone — the engine's own
/// heuristic mapping (punctuation, digits, case shape), pinned by
/// the differential test. Lowercase words take the noun rules (the
/// highest-value suffix rules); uppercase-led words keep the
/// proper-noun convention; nothing here depends on context.
fn pos_for(token: &str) -> Upos {
    if token.chars().all(|c| !c.is_alphanumeric()) {
        Upos::Punct
    } else if token.chars().all(|c| c.is_ascii_digit()) {
        Upos::Num
    } else if token
        .chars()
        .find(|c: &char| char::is_alphabetic(*c))
        .is_some_and(char::is_uppercase)
    {
        Upos::Propn
    } else if token.chars().any(char::is_alphabetic) {
        Upos::Noun
    } else {
        Upos::X
    }
}

/// The shared normalizer: spacy rule tables plus a per-type cache.
/// Types (not instances) are cached because part of speech is
/// token-intrinsic here — same text, same lemma, everywhere.
struct LemmaNormalizer {
    lemmatizer: Lemmatizer,
    cache: HashMap<String, Vec<String>>,
}

impl LemmaNormalizer {
    fn variants(&mut self, token: &str) -> Vec<String> {
        if let Some(hit) = self.cache.get(token) {
            return hit.clone();
        }
        let lower = token.to_lowercase();
        let mut out = vec![lower.clone()];
        for lemma in self.lemmatizer.lemmatize(token, pos_for(token), 0) {
            let lemma = lemma.to_lowercase();
            if lemma != lower && keep_variant(&lemma) {
                out.push(lemma);
            }
        }
        out.sort();
        out.dedup();
        self.cache.insert(token.to_string(), out.clone());
        out
    }
}

static NORMALIZER: OnceLock<Mutex<LemmaNormalizer>> = OnceLock::new();

fn normalizer() -> &'static Mutex<LemmaNormalizer> {
    NORMALIZER.get_or_init(|| {
        Mutex::new(LemmaNormalizer {
            lemmatizer: Lemmatizer::english_rule(),
            cache: HashMap::new(),
        })
    })
}

/// Chunking shared by grouped expansions: one entry per
/// whitespace chunk, each holding the hyphen-split subparts in
/// original case (part of speech is case-shaped — lowercasing here
/// would change the rules that fire downstream). Callers add the
/// joined compound when it adds a form.
fn split_chunks(text: &str) -> Vec<Vec<String>> {
    let mut chunks = Vec::new();
    for chunk in text.split_whitespace() {
        let mut subparts = Vec::new();
        for part in chunk
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
            .filter(|part| !part.is_empty())
        {
            for sub in part.split('-').filter(|sub| !sub.is_empty()) {
                subparts.push(sub.to_string());
            }
        }
        if !subparts.is_empty() {
            chunks.push(subparts);
        }
    }
    chunks
}

/// Grouped expansion of one text: one group per whitespace chunk,
/// each group holding the chunk's surface forms, their rule lemmas,
/// and the dehyphenated compound plus its lemmas. Groups feed the
/// AND-of-OR match; the flat union feeds index content and gating.
#[must_use]
pub fn lemma_groups(text: &str) -> Vec<Vec<String>> {
    let normalizer = normalizer();
    let mut engine = common_core::sync::lock(normalizer);
    let mut groups = Vec::new();
    for subparts in split_chunks(text) {
        let mut group = BTreeSet::new();
        for sub in &subparts {
            group.extend(engine.variants(sub));
        }
        if subparts.len() > 1 {
            let joined: String = subparts.join("");
            group.extend(engine.variants(&joined));
        }
        if !group.is_empty() {
            groups.push(group.into_iter().collect());
        }
    }
    groups
}

/// Surface-only groups: same chunking as `lemma_groups`, but each
/// group holds only the lowercased surface forms (plus the joined
/// compound) — no engine variants. The lemma-off ablation varies
/// query construction only; the index (surface + appended lemmas)
/// stays fixed, so structure must stay identical here.
#[must_use]
pub fn surface_groups(text: &str) -> Vec<Vec<String>> {
    let mut groups = Vec::new();
    for subparts in split_chunks(text) {
        let mut group = BTreeSet::new();
        for sub in &subparts {
            group.insert(sub.to_lowercase());
        }
        if subparts.len() > 1 {
            group.insert(subparts.join("").to_lowercase());
        }
        if !group.is_empty() {
            groups.push(group.into_iter().collect());
        }
    }
    groups
}

/// Flat expanded term set: the union of all groups, sorted.
#[must_use]
pub fn expanded_terms(text: &str) -> Vec<String> {
    let mut terms = BTreeSet::new();
    for group in lemma_groups(text) {
        terms.extend(group);
    }
    terms.into_iter().collect()
}

/// Novel lemma tokens for index content: expansion minus the surface
/// forms FTS already indexes. Appending only these keeps the content
/// byte-close to the surface text while carrying inflections.
#[must_use]
pub fn novel_lemmas(text: &str) -> Vec<String> {
    let surface: BTreeSet<String> = common_core::string::fts_match_tokens(text)
        .into_iter()
        .collect();
    expanded_terms(text)
        .into_iter()
        .filter(|term| !surface.contains(term))
        .collect()
}
