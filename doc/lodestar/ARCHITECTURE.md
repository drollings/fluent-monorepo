# lodestar — Architecture

> Map for code assistants. Goals without mechanism live in
> `VISION.md`; this document describes the mechanism as built: which
> file owns what, how the planes compose, and what already exists so
> nothing gets reimplemented. Every module named below exists under
> `src/lodestar/src/` (or the stated sibling path) — check before
> adding a row.

## What it is

`lodestar-core` (`src/lodestar/`) is the consumer-layer crate: it
composes domain capabilities (shared ladders, RRF kernel, gate
helpers, supervision, dependency graph, HTTP client) into
application logic. The `lodestar` binary (`src/bin/lodestar/`) owns
the CLI surface and stays thin: serving verbs are pure compute plus
format over the core pipeline, batch reuses serial paths verbatim,
machine output goes to stdout and diagnostics to stderr.

## The three planes in code

| Plane | Entry points | Owns |
|---|---|---|
| Ingest | `sync.rs` (`run_sync`, `select`), `extract.rs`, `index.rs`, `vectors.rs`, `resolve.rs` | Discovery, parsing, change-gating, the one lexical index, exact vector default, call/caller edges |
| Read | `route.rs`, `verbs.rs`, `gate.rs`, `recall.rs`, `composer.rs`, `graph.rs`, `intent.rs`, `lemma.rs` | Intent-routed recall, exact verbs, one gate, single-kernel fusion, verified composition |
| Maintain | `fix.rs`, `comment_fix.rs`, `scores.rs`, `scoring.rs`, `watch.rs` | Standalone fix loops, earned score store, shadow scoring, debounced hot-reload |

Sync and query never import the maintain plane (compile-enforced
by test); the binary calls maintain only from its fix verbs.

## Store of record

| Store | Role | Code |
|---|---|---|
| Source tree | Truth; everything derives from it | — |
| State dir (`generation.json` marker v1, `files.json` states, `manifest.jsonl`, `receipts.jsonl` per-symbol interface + doc + content hashes, `audit.json` cursor, `query_hits.jsonl` telemetry, `nlp-tables.bin` frozen tokenizer tables) | Freshness + continuity; atomic renames, commit order index → manifest → receipts → files | `sync.rs` (`SCHEMA_VERSION = 1`, `MARKER_FILE`, `STATES_FILE`, `RECEIPTS_FILE`, `MANIFEST_FILE`, `AUDIT_FILE`, `QUERY_HITS_FILE`), `compiled_tables.rs` (`TABLES_FILE`) |
| Derived index (`index.db`: content table + FTS5 over name/content/doc, `calls` table, `file_imports` edges) | Disposable; refused on marker mismatch, rebuilt from the tree | `index.rs` (`INDEX_FILE`, weights `[1.0, 2.0, 1.0, 1.0]`) |
| Earned scores (`scores.db`, hash-keyed model tier with per-model partition and prompt-shape keys) | Durable; survives index rebuilds because it lives beside, never inside, the index | `scores.rs` (`SCORES_FILE`, `ScoreSource` rule/model tiers) |
| Control state (fix journal/intents/stuck, comment journal/drafts) | Durable and not derivable; killed runs reconcile from live bytes | `fix.rs` (`fix-journal.jsonl`, `fix-intents/`, `fix-stuck.json`), `comment_fix.rs` (`comment-journal.jsonl`, `comment-drafts.json`) |

SQLite serializes writers — batch around it, never fight it.
In-process locks never cross processes; every cross-process invariant
uses the DB or filesystem as arbiter.

## Module map (`lodestar-core`)

### Ingest plane

| Module | Responsibility |
|---|---|
| `pipeline.rs` | Staged ingest skeleton: supervised waves over the dependency graph, stop at first failed/panicked/cancelled wave |
| `extract.rs` | `LanguagePlugin` trait (parser/behavior/resolution as associated types); Rust + Python walkers recording functions/methods/types/consts/modules with 1-based spans, raw callee sites and imports; no `unsafe` |
| `sync.rs` | The only ingest entry: stat+hash gating, single generation marker, purge on delete, eval-corpus exclusion, loud failures (missing root errors, empty extensions warn, claimed-but-fully-excluded fails naming the sample); symlinked files skipped loudly; per-symbol receipt rows (interface, doc, content hashes); receipt-triple fragment skips with edge-touched exclusion; rotating hash-audit sample (`audit.json` cursor plus `query_hits.jsonl` telemetry) with a clean no-op fast path |
| `index.rs` | The one lexical index: content table + external-content FTS5 (4 weighted columns, AND-first + OR fallback, filter pushdown); reads run zero DDL; rebuilds whole on missing DB |
| `vectors.rs` | Exact-default store: SQL vectors + staged memtable merged in `search_exact`, every candidate verified by content hash (paged lookups); the graph arm unbought, no graph code exists |
| `resolve.rs` | Index-free resolution: exact callee matching (args/receivers stripped, never stemmed), longest-prefix import binding with fail-closed dangling, dependents over the shared dependency graph |
| `watch.rs` | Debounced hot-reload core (stability windows, removal/modification pairing); the loop feeds the one shared sync entry, never a second writer path |

### Read plane

| Module | Responsibility |
|---|---|
| `intent.rs` | Closed structural rule table over routing signals (caller/definition/conceptual/unknown); advisory alone until a blind set earned steering |
| `route.rs` | Intent-routed recall: caller-seeking serves the verbs callers path, definition-seeking serves symbol lookup, everything else runs the ladder; a gated fallback serves the ladder arm when the verbs arm starves, so steering lifts but never starves |
| `verbs.rs` | Exact verbs over the index (symbol/callers/calls/implementations) with disambiguation ids, verified lines, empty on unknown |
| `recall.rs` | Ordered ladder (precise → phrase → vector) through the shared ladder combinator; first non-empty rung wins; grouped-AND-of-OR lemma chunking with flat-OR fallback; verified-edge overlap promoter (promotion-only stable re-sort post-gate, ties keep order) |
| `lemma.rs` | One shared normalizer both sides via the spacy rule tables (plurals, hyphen bridges, surface preservation, stem protection); gate and MATCH count filler-blind atoms on one shared list |
| `compiled_tables.rs` | Persisted tokenizer exception tables (`nlp-tables.bin` per state dir, content-keyed, version-guarded, verify-by-hash): the frozen deterministic tables in canonical sorted form, built lazily on first serving use, never at index time; regexes stay per-process |
| `gate.rs` | Two-axis gate (term floor = task value, vector margin = producer self-doubt) with one policy home per surface; `max_grounded_atoms` is the tested seam rankers compose; subject-naming meter (`subject_coverage` over symbol/verified edges/doc via `subject_atoms` with filler-target fallback) plus enriched-vs-stripped grounding audit, both report-only; honest-abstention pass (`apply_naming_abstention` behind default-off `require_subject_naming`) empties naming-zero kept sets when enabled, currently shadow |
| `composer.rs` | Pre-correlated answers (symbol, signature, callers/callees with verified lines, impact radius) with hash-verified citations at render; missing evidence renders as gaps, collisions as disambiguation gaps |
| `graph.rs` | Headless graph facades: module discovery and call webs as versioned JSON (`lodestar.module-graph/1`, `lodestar.call-web/1`); unknown focus serves empty, depth capped at 8 with named refusal |

### Maintain plane

| Module | Responsibility |
|---|---|
| `fix.rs` | Standalone format/mechanical-lint waves with fingerprints, witness pass to fixpoint, journaled intents with revert records, unique-name rename adoption, stuck flags, verify sweep that reports but never gates |
| `detectors.rs` | Deterministic comment detectors (dead refs, signature drift, TODO aging at the 180-day bar, simhash duplication, template markers) plus doc extraction with line extents and the hand-labeled corpus |
| `scoring.rs` | Shadow-only closed-verdict scoring (stale/ok/verbose) with strict schema parsing and the ordered raw-then-fenced ladder; every fault degrades to `Unjudged`; drift suspects judged through the decision role with capped fenced excerpts (prompt shape v2, rotation-salted options), everything else keeps the v1 JSON prompt |
| `scores.rs` | Earned-persistence store: hash-keyed rows with provenance tiers, idempotent upserts, per-file reads; written only by explicit offline commands; hard per-model partition with prompt-shape keys (a model, shape, or doc bump always misses) plus latest-shape reads for the fix loop |
| `comment_fix.rs` | Mechanical comment repairs over calibrated verdicts: template placeholders and proven renames auto-apply with line-grade receipts; human prose yields sorted drafts; conflicts degrade to drafts; `--revert` restores live post-images only |

### Cross-cutting

| Module | Responsibility |
|---|---|
| `scorecard.rs` | Measured-vs-baseline ratchets (accuracy, control abstain, paraphrase spread, latency, hygiene); baselines update only with recorded reason |
| `config.rs` | Runtime settings from the shared guidance-context file: same JSON shape, same flag/env/file/default precedence, lodestar's own role mapping (scoring chat, decision systemone); blank means fail-closed, never a baked-in endpoint |
| `hygiene.rs` | Golden-text leak lint over shipped text (self-quote, literal-class, and inline-test exemptions proven by planted violations) |
| `perf.rs` | Seeded corpus generator plus peak-RSS reader feeding the parser and sync benches |

## Serving verbs (`src/bin/lodestar/`)

`init`, `index`, `explain` (+ `explain-batch`, + `--profile` with
byte-identical stdout), `serve` (stdio MCP), `watch`, `fix`
(+ `--check`), `fix-comments` (+ `--check`, `--revert`,
`--rename OLD=NEW`), `modules`, `call-web`, `mcp` one-shot,
`scorecard`, `score` (+ `--root`, `--suspect-model`), plus the bench-only `search`/`search-batch`
harness contract (`--ablate` hidden switch). `serve.rs` owns budgets
(`FanoutBudgets` per-tool caps), formats, and transports; `openai.rs`
owns the production OpenAI runner (the sole network path, pinned by
the hermeticity guard) plus the decision-role runner (systemone
choice over the same endpoint); `score.rs` owns the explicit offline scoring
command (model tier only, todo-marked docs skipped, idempotent
converge; drift suspects judged with excerpts via the decision role).

## Calibration summary (bars as built)

Forward retrieval bars: X ≥ 0.45, Y-R ≥ 0.8, Y-P-table ≥ 0.85
(re-derived with ceiling evidence; golden-only Y-P stays below by
design). Final retrieval: X 0.567, Y-R 0.827, Y-P-table 0.865 —
M23/M25 unblocked on this retrieval. Model-verdict bars: agreement
16/17, controls 4/4 clean, stability 4/4, confidence error 0.106.
Detector bars: per-detector precision/recall 1.0 observed with the
rule-of-three honesty appendix. Steering bars: steer iff confidence
≥ 0.7 with a resolving target; misroute budget 0.030 against 0.20.
MDE 0.05 throughout: sub-0.05 deltas are diagnostic, never claims.

## Open frontiers (owned by nobody yet)

Literal/doc-prose tail (no separating signal found); rank-depth as
a mechanism (refuted — buried goldens statistically identical to
the junk above); quote-block comment surgery; automatic rename
wiring into the comment loop; verbose comment judgments (the
decision role never emits them) and offline temperature refits;
the vector graph question (reopened on measured scale failure,
not pre-decided).
