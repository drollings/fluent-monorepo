#![cfg_attr(not(test), forbid(unsafe_code))]
// Test builds allow explicitly-scoped `unsafe` for process-env
// manipulation (`std::env::set_var` is `unsafe` in edition 2024).
#![deny(unsafe_code)]

//! `lodestar-core`: monorepo-native best-of-breed code intelligence.
//!
//! Consumer-layer crate: it will compose domain capabilities into
//! application logic. Conventions (binding on every contributor):
//! planning documents and milestone identifiers never appear in
//! source code or comments; unit tests live beside the crate under
//! `tests/` and are wired in with a `#[path]` forwarder, never as
//! inline `mod tests`.

/// Stable one-line crate description for CLI help and agents.
pub const DESCRIPTION: &str = "Monorepo-native best-of-breed code intelligence";

/// Hermetic quality gates: measured values vs a checked-in baseline.
pub mod scorecard;

/// Golden-text leak lint: shipped code must not contain golden queries.
pub mod hygiene;

/// Staged ingest pipeline: discover → parse → index → resolve →
/// embed → write, supervised as one ordered wave.
pub mod pipeline;

/// Tree-sitter extraction behind a language-plugin seam: one trait
/// per language, grammars behind associated types, no per-language
/// branches in callers.
pub mod extract;

/// Change-gated sync: stat+hash gating, one generation marker, purge
/// on delete, eval exclusion at selection, loud failures. Facts only:
/// no fixes, no inference, no summaries in this path.
pub mod sync;

/// Runtime settings from the shared guidance-context file: same
/// JSON shape, same precedence, lodestar's own role mapping.
/// Nothing baked in — blank means fail-closed.
pub mod config;

/// Debounced watch core: per-path stability windows with
/// removal/modification pairing. The watcher loop feeds
/// observations and runs settled bursts through the one shared sync
/// entry — never a second writer path.
pub mod watch;

/// Deterministic corpus generation plus peak-RSS reading: the shared
/// input to the bulk and parser benchmarks (two in-tree consumers).
pub mod perf;

/// SQLite FTS5 fragment index: one weighted lexical index over symbol
/// rows (AND-first, OR fallback, filter pushdown). The only index
/// until a bake-off buys a second one — never two implementations.
pub mod index;

/// Exact-default vector store: committed rows plus a staged memtable,
/// cosine recall verified by content hash. The graph arm is unbought,
/// so dispatch composes the shared policy with no built graph.
pub mod vectors;

/// Call/caller edges with exact callee matching plus dependents-of
/// over the workspace dependency graph — impact answers ride both.
pub mod resolve;

/// Exact verbs over the index: symbol, callers, calls, and
/// implementations. Collisions stay listed, unknown names stay empty.
pub mod verbs;

/// Relevance gate ahead of serving: task-value grounding plus
/// producer self-doubt on separate axes, strictness decided once per
/// surface. Gating narrows; it never invents.
pub mod gate;

/// Shared lemma normalizer: one function for query and index sides,
/// composing the spacy rule engine without its document pipeline.
/// Both sides agree bitwise by construction — the H-23 class cannot
/// recur.
pub mod lemma;

/// Ordered recall ladder with single-kernel fusion: precise, then
/// phrase, then vector — first non-empty rung wins and later rungs
/// never run. The ordered fallback composes the shared ladder
/// combinator; fusion composes the single RRF kernel over fragment
/// ids (every rung already keys by fragment, so ck's granularity
/// mapping has nothing to do — the day a line-granularity route
/// lands, it maps into fragment spans at the call site, never in a
/// second kernel). Deep vector votes drop beside lexical backing
/// and stay decisive alone.
pub mod recall;

/// Pre-correlated answer composer: one response fusing symbol,
/// signature, callers/callees with verified call sites, and impact
/// radius — composed from verb, recall, and graph evidence, never
/// re-derived. Citations hash-verified against live bytes at render.
pub mod composer;

/// Intent verdicts from routing signals: caller-seeking,
/// definition-seeking, conceptual, or unknown. Structural rules over
/// predicate/subject/object — never regexes. Advisory only: nothing
/// steers on these until a later milestone earns it.
pub mod intent;

/// Intent-routed recall: caller-seeking serves the verbs callers
/// path, definition-seeking serves symbol lookup, everything else
/// runs the ordered ladder. Steering needs a resolved symbol and a
/// non-empty verbs answer, else the ladder serves — an
/// unresolvable target is never an empty answer.
pub mod route;

/// Compiled NLP tables persisted per state dir: content-keyed,
/// version-guarded, verify-by-hash. Served queries warm the shared
/// pipeline from the artifact; tests and unwarmed paths build fresh.
pub mod compiled_tables;

/// Standalone maintenance command: format/lint waves with fingerprints,
/// a witness pass, journaled intents with revert records, rename
/// adoption, and stuck flags. Reads live bytes plus receipts; sync and
/// query never import it (a read never mutates).
pub mod fix;

/// Mechanical comment repairs over calibrated verdicts: template
/// placeholders and proven renames auto-apply with receipts;
/// human prose yields drafts and stays byte-identical.
pub mod comment_fix;

/// Deterministic comment detectors with zero model involvement:
/// dead references, signature drift, TODO aging, duplication via
/// content simhash, and template placeholders. Pure over live bytes
/// and recorded hashes; nothing persists and nothing steers here.
pub mod detectors;

/// Shadow-only comment scoring over the OpenAI endpoint: closed
/// verdicts, strict schema parsing, stub runners in tests. Verdicts
/// stay advisory; nothing persists and nothing steers here.
pub mod scoring;

/// Earned-persistence store for calibrated comment verdicts:
/// hash-keyed rows with provenance tiers, written only by
/// explicit offline commands — never by sync, query, or fix.
pub mod scores;

/// Headless graph facades over the synced index: module discovery
/// and call webs as versioned JSON. One facade feeds both frontends
/// (terminal JSONL, graphical panes) — never two derivations.
pub mod graph;

#[cfg(test)]
#[path = "../tests/description.rs"]
mod description_tests;

#[cfg(test)]
#[path = "../tests/scorecard.rs"]
mod scorecard_tests;

#[cfg(test)]
#[path = "../tests/hygiene.rs"]
mod hygiene_tests;

#[cfg(test)]
#[path = "../tests/architecture.rs"]
mod architecture_tests;

#[cfg(test)]
#[path = "../tests/pipeline.rs"]
// SAFETY scope: env-var setup only; production code stays `deny(unsafe_code)`.
#[allow(unsafe_code)]
mod pipeline_tests;

#[cfg(test)]
#[path = "../tests/extract.rs"]
mod extract_tests;

#[cfg(test)]
#[path = "../tests/sync.rs"]
mod sync_tests;

#[cfg(test)]
#[path = "../tests/watch.rs"]
mod watch_tests;

#[cfg(test)]
#[path = "../tests/perf.rs"]
mod perf_tests;

#[cfg(test)]
#[path = "../tests/index.rs"]
mod index_tests;

#[cfg(test)]
#[path = "../tests/vectors.rs"]
mod vectors_tests;

#[cfg(test)]
#[path = "../tests/resolve.rs"]
mod resolve_tests;

#[cfg(test)]
#[path = "../tests/xlang.rs"]
mod xlang_tests;

#[cfg(test)]
#[path = "../tests/verbs.rs"]
mod verbs_tests;

#[cfg(test)]
#[path = "../tests/intent.rs"]
mod intent_tests;

#[cfg(test)]
#[path = "../tests/lemma.rs"]
mod lemma_tests;

#[cfg(test)]
#[path = "../tests/gate.rs"]
mod gate_tests;

#[cfg(test)]
#[path = "../tests/recall.rs"]
mod recall_tests;

#[cfg(test)]
#[path = "../tests/abstain.rs"]
mod abstain_tests;

#[cfg(test)]
#[path = "../tests/composer.rs"]
mod composer_tests;

#[cfg(test)]
#[path = "../tests/graph.rs"]
mod graph_tests;

#[cfg(test)]
#[path = "../tests/fix.rs"]
mod fix_tests;

#[cfg(test)]
#[path = "../tests/compiled_tables.rs"]
mod compiled_tables_tests;

#[cfg(test)]
#[path = "../tests/comment_fix.rs"]
mod comment_fix_tests;

#[cfg(test)]
#[path = "../tests/no_local_inference.rs"]
mod no_local_inference_tests;

#[cfg(test)]
#[path = "../tests/detectors.rs"]
mod detectors_tests;

#[cfg(test)]
#[path = "../tests/scoring.rs"]
mod scoring_tests;

#[cfg(test)]
#[path = "../tests/scores.rs"]
mod scores_tests;

#[cfg(test)]
#[path = "../tests/config.rs"]
mod config_tests;

#[cfg(test)]
#[path = "../tests/hermetic.rs"]
mod hermetic_tests;

#[cfg(test)]
#[path = "../tests/route.rs"]
mod route_tests;

#[cfg(test)]
#[path = "../tests/harness.rs"]
mod harness_tests;
