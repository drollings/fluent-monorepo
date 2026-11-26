# DECISIONS — `lodestar` append-only benchmark log

> Opened at M6. Every entry: what ran, exact command, measured numbers,
> verdict (keep/kill/defer), and the bars the next milestone inherits.
> Numbers are same-machine only; cross-machine deltas are noise, never
> claims. Cost axis only — no entry here may steer a quality decision.

## M6 — bulk-ingest baseline + parser benches (open the log)

- Commands (repo root, Linux):
  `cargo bench -p lodestar-core --bench parse`
  `cargo bench -p lodestar-core --bench sync`
  Corpus: deterministic `perf::gen_corpus`, seed 20261126, 650 files
  (~2:1 rs:py, 156,195 bytes); bulk benches use fresh tempdirs per
  sample (fresh) or one primed tree (resync). Runtime: tokio
  current-thread; criterion 0.8 (bulk sample_size 10, parse 100).
- Measured (means; machine-readable twin at
  `bench/results/lodestar-m6.json`):
  parser symbols/s — rust small 42,899 (23.31 us), medium 44,879
  (490.2 us, 22 sym), large 46,195 (4.762 ms, 220 sym); python small
  55,194 (18.12 us), medium 60,297 (364.9 us), large 61,249
  (3.592 ms). Bulk fresh 88.275 ms (7,363 files/s, ~1.77 MB/s);
  converged resync 6.379 ms (~14x faster — the stat fast path holds);
  peak RSS 29,847,552 bytes (28.5 MiB).
- Profile read: throughput is flat per symbol from 1 to 220 symbols,
  so per-call parser construction is amortized, not dominant — the M3
  pooling deferral stands (no thread-local parsers, no ResultPool, no
  limiter) until a corpus shows contention. Bulk cost is per-file
  overhead (stat+read+parse+atomic writes on ~240-byte files), not
  grammar walking.
- Bars pre-registered (all required for every later milestone):
  same-machine wall within 2x of the means above; absolute floors
  rust_large >= 23,000 sym/s, python_large >= 30,000 sym/s; bulk fresh
  <= 353.1 ms, resync <= 25.6 ms; RSS < 256 MiB. Kill rule: any axis
  regressing beyond its band kills; battery must show 0 moves (M6
  touches no retrieval — content classes stay at the M1 floor).
- Verdict: KEEP (baseline opened; T9 benches land as the permanent
  timing-regression signal via `cargo bench -p lodestar-core`).

## M7 — lexical bake-off: FTS5 kept, tantivy spike deleted (numbers inside)

- Commands: `cargo bench -p lodestar-core --bench sync` (fresh with
  index build, converged resync, query) and the deleted
  `benches/tantivy_spike.rs` (same 650-file/seed-20261126 corpus,
  single-threaded 15 MB writer, TopDocs 10, same 3 queries).
- Measured (means): ingest wall — FTS full sync 177.64 ms
  (3,659 files/s; +101% vs the M6 no-index baseline, i.e. ~90 ms
  FTS-build cost) vs tantivy index-only 109.68 ms (5,926 files/s;
  spike skips sync bookkeeping, so the comparison favors tantivy).
  Query (3 queries/iter) — FTS 1.6115 ms (~537 us/query, AND+OR
  two-pass) vs tantivy 150.52 us (~50 us/query, ~10x). Memory
  (process VmHWM peak) — FTS 35,442,688 bytes (33.8 MiB) vs tantivy
  78,270,464 bytes (74.6 MiB), ~2x for FTS.
- Verdict: KEEP FTS5; tantivy spike deleted (bench file + dev-dep
  removed, no production code ever touched it). Why the speed wins
  do not buy tantivy: both engines are sub-second on bulk and
  sub-millisecond per query, so the gaps buy nothing any serving
  budget can feel (M18 bounds are model-call dominated); against
  that, FTS5 wins memory 2x, wins the explicit debuggability axis
  outright (sqlite CLI forensics over opaque segments), adds zero
  dependencies (tantivy would add ~15 transitive crates), and its
  hermetic tests prove byte-identical rebuilds plus concurrent-open
  safety. Zero battery movement either way (bin search untouched).
- Bars carried forward: FTS ingest wall and query latency are now
  ratcheted by `cargo bench -p lodestar-core --bench sync` (M6 bars
  stand for parse/gate; bulk-fresh bar widens to <= 353.1 ms wall
  which the with-index 177.64 ms holds). M8 may re-open the engine
  question only with a corpus where FTS latency actually binds.

## M8 — exact-default vector store (graph unbought, seams composed)

- Commands: `cargo test -p lodestar-core --lib vectors`
  (12 tests), `cargo bench -p lodestar-core --bench sync` (unchanged
  M7 numbers — no query path changed).
- What shipped: `vectors` module — `fragment_vectors` table in the
  shared `index.db`, explicit offline `backfill`, in-memory staged
  memtable (stage/update/retire/drain), `search_exact` (committed +
  staged merged, every candidate verified by content hash against
  live fragments, orphans and drift dropped per row), deterministic
  score-desc/id-asc order, path filter pushdown reusing the FTS
  filter type. No sync-path integration: the M6 bulk budget
  (177.6 ms with index build) has no room for embedding, so no model
  runs in any default path — backfill plugs a caller-supplied
  embedder later (serving time, never sync time).
- Buy-bar verdicts: bottleneck bar FAILS (exact scan over the 650-file
  corpus is microseconds — no profiled path needs a graph); parity
  bar HOLDS (staged-vs-drained searches byte-identical in-test;
  frozen battery untouched — bin serving path byte-identical, 0 moves
  by construction); drain cadence DETERMINISTIC (drain-on-backfill,
  one commit). Per the milestone's own kill rule the graph arm stays
  unbought and unbuilt — there is no graph code, only the Exact pin.
- Seams composed, nothing reimplemented: cosine/top-K/distance
  mapping via `search-vector::math::{knn_brute_force,
  scored_hits, distance_to_similarity}` over the `vector-math` leaf
  kernel; dispatch via `search-vector::hnsw::{AdaptiveHnsw,
  Dispatch}` (`for_fragments`, built=false — `BruteForce` by
  construction, one vocabulary, no second enum). Deliberately NOT
  reused, with reasons: `VectorStore` trait (self-declared test seam,
  in-memory, no persistence/verification), `VectorDocStore`
  (node-oriented, no content-hash verification contract), and the
  guidance staged/verify maps (tool-crate code — wrong layer for a
  shared dependency). No crate changes needed: all three shapes
  already existed and fit as-is.
- Verdict: KEEP (exact path; graph re-opens only with a profiled
  bottleneck + parity + calibrated cadence on a real corpus).

## M9 — index-free resolution + dependents (no guessing)

- Tests: `cargo test -p lodestar-core --lib resolve` (12 tests: T4
  resolver units, dot-receiver + stem-protection, dependents goldens,
  rename re-derivation).
- What shipped: `resolve` module (pure functions over extracted
  tables) — `callee_name` (strip args, last `::`, last `.`; local
  3-line copy of the shared shape, not a cross-tool import),
  `resolve_calls` (global exact-name index, all matches recorded,
  enclosing caller attached), `resolve_import` (Rust crate-absolute
  + `self`/`super` chains, Python dotted + relative levels, longest
  file-prefix wins, dangling → `None`), `dependents_of` (callers via
  edge scan + transitive file dependents via the shared
  `DependencyGraph`, never a hand tracker). Extractors record raw
  `imports` per file (Rust `use` groups expanded, Python relative
  levels kept as leading dots).
- Verdict: KEEP. Rename semantics pinned as re-derivation (old names
  fail closed, no ghost edges); continuity adoption stays in the fix
  loop per the M5 move.

## M10 — exact verbs over the index (no guessing)

- Tests: `cargo test -p lodestar-core --lib verbs` (6 goldens:
  collisions, wrapper-only callers with verified lines, outgoing
  callees, cross-file implementations, unknown-name empties,
  higher-order fail-closed).
- What shipped: `calls` table in the shared `index.db` (written by
  the index build beside fragments — no sync changes needed),
  `verbs` module (`symbol`/`callers`/`calls`/`implementations`,
  all exact SQL, stable fragment ids for collisions, empty on
  unknown). Enclosing-caller attribution reuses the resolver seam.
- Deliberately out of scope, pinned by test: higher-order argument
  passing (`apply(log)`) invents no edges — no scope analysis, no
  junk. The bar to close it is named (use-site scope tracking),
  not silently dropped.
- Battery slice: green by construction (bin serving path untouched —
  no `M` entries under `src/bin/lodestar`, harness contract stands).

## M11 — ordered recall ladder + single-kernel fusion (0 moves)

- Tests: `cargo test -p lodestar-core --lib recall` (10 tests: G6
  ladder/suppression/cascade, fusion arithmetic, floor behavior,
  interaction, per-route tripwires, limit).
- What shipped: `recall` module — precise → phrase → vector rungs
  through the shared ladder combinator (first non-empty wins, later
  rungs never run, errors abort), fusion through the single shared
  RRF kernel over fragment ids with canonical posting order,
  deep-vector floor (drops beside lexical backing, decisive alone),
  `attempted` audit trail separating suppression from abstention.
  No second kernel (ck's line→chunk mapping has nothing to map —
  every rung already keys by fragment id, documented at the seam).
- Battery re-score: `bench run-live` on the frozen dev set —
  n=192, nDCG 0.0677, exit 0, all-empty retrieval (abstention
  contract holds). 0 unpredicted moves: the serving path is
  byte-identical (no bin changes) and the floor matches M1 exactly.
- Verdict: KEEP. Gating (junk suppression) stays the M12 job — the
  ladder recalls, the gate refuses.

## M12 — relevance gate, one policy home (junk narrows, never serves)

- Tests: `cargo test -p lodestar-core --lib gate` (8 tests: G6
  units, camel grounding without substring, vector-margin axis,
  fail-open vs strict, one policy home, empty-terms keep-all) plus
  shared camel-token doc tests in `common-core`.
- What shipped: `gate` module — `RecallGate`
  (term floor + self-normalized vector margin + fail-open switch,
  keep-all default), `scaled_min_terms`, `policy_for_surface`
  (Search/MCP strict, Vector fail-open; margin stays keep-all on
  every surface until calibration), `apply_gate` post-fusion with
  per-hit content grounding and vector-only margin narrowing.
  `RecallHit` carries route provenance for the margin axis.
  Query terms reuse `fts_match_tokens`; candidate tokens reuse the
  new shared `tokens_with_camel_subtokens` home in `common-core`
  (guidance keeps its copy — migration is a separate measured
  change, not smuggled here).
- Controls: M11 dev re-score stands as the check — 192/192 empty
  including every control, `control_abstain_rate` 1.0, identical
  pattern. Kill on any flip holds for every later milestone.
- Verdict: KEEP. Margin values stay uncalibrated by doctrine
  (mechanism live, value keep-all); M16 calibrates the floor.

## M13 — lemma normalization via the shared normalizer (engine gaps logged)

- Tests: `cargo test -p lodestar-core --lib lemma` (8 tests:
  surface preservation, plural convergence both directions, hyphen
  bridge, stem protection both directions, engine-gap tripwire,
  differential parity, paraphrase sets, recall-level inflection) plus
  `common-core` doc tests for the new shared home.
- What shipped: `lemma` module — one normalizer for query and index
  sides (grouped AND-of-OR expansions, flat OR fallback, gate
  grounding on the expanded set, novel lemmas appended to FTS
  content at build). It composes the spacy rule tables directly
  (same rules, same per-token part of speech — pinned by a
  differential test against the engine) without the document
  pipeline, because the pipeline costs 9.2 s on the 650-file bulk
  (tokenizer-dominated, batching does not help): 50x over the M6
  bar, so the full path is dead by measurement, not taste.
- Engine boundary, honestly recorded (tripwire test, not a promise):
  the rule tables map reprocess→reproces and leave reprocessing
  untouched in every context probed, so the reprocess family cannot
  converge under any shared normalizer built on them. Stem forms
  (terminal vs terminal_failure) never converge either — verified,
  protected by construction. Delivered instead: plurals (files/file
  both directions), hyphen bridges, exact-surface preservation.
- Cost: bulk fresh 282.91 ms (was 177.64; +105 ms lemma work, bar
  353.1 holds), resync 6.57 ms (unchanged — gating skips the work),
  query 1.67 ms (was 1.61, noise), RSS 40.0 MB (cap 256 MiB).
  Paraphrase stable by construction (bin untouched — scorer refuses
  empties identically).
- Verdict: KEEP (reduced scope). Full inflection convergence needs
  engine-table fixes upstream, out of scope.

## M14 — routing-signal intent layer, advisory only (1.000/1.000/1.000)

- Tests: `cargo test -p lodestar-core --lib intent` (4 tests: G8
  tune goldens, held-out goldens, must-not-route controls,
  per-intent calibration report).
- What shipped: `intent` module — `classify` over spacy routing
  signals (predicate/subject/object + role slots, full pipeline
  parse ~1.5 ms/query, hermetic embedded tables) through a closed
  structural rule table (caller: call/use/caller patterns;
  definition: define/what-is/where/definition-of; conceptual:
  how-why/explain/about). No regexes over raw text; unprobed
  phrasings fall through to Unknown by construction.
- CALIBRATION (same milestone): 16 tune goldens (regression pins),
  7 held-out goldens (same structures, new symbols — the only
  split whose bars mean anything), 9 controls (nonsense, empty,
  bare terms, lone verbs). Measured: per-intent precision/recall
  1.000/1.000 on all three intents; held-out misroutes 0; controls
  0 routes, confidence exactly 0.0. Misroute rate (task-value) and
  confidence (producer self-doubt, uncalibrated by doctrine) both
  reported. The layer advises only — nothing steers on verdicts;
  steering waits on a later milestone with these bars as the gate.
- Known limit, logged not hidden: unprobed phrasings may parse
  into uncovered structures (parser variance); the full set
  re-runs on any rule change (tripwire by construction).
- Verdict: KEEP (advisory). M15 composer is the first consumer.

## M15 — pre-correlated answer composer (gaps, never silence)

- Tests: `cargo test -p lodestar-core --lib composer` (5 goldens:
  full correlation with verified lines, unknown-symbol gaps,
  stale-bytes labeling, missing-evidence gaps, collision
  alternatives).
- What shipped: `composer` module — one additive envelope
  (schema-versioned, intent, rung route, axis-named confidence,
  symbol + alternatives, callers/callees with verified lines,
  impact radius, verified citations, explicit gaps, worst-of
  freshness, resolution string). Composed from verb/recall/graph
  evidence, never re-derived; docstrings stay gaps until the
  comment phase owns them. Hash verification at render against
  live bytes; stale cites label and file gaps, nothing drops
  silently. Confidence: fresh-fraction with TaskCertified iff a
  fresh primary backs it, else ProducerOrderOnly.
- Battery: green by construction (bin serving path untouched —
  no bin changes this milestone; the M11 all-empty re-score
  stands).
- Verdict: KEEP. M18 wires the verbs; the composer serves symbol
  answers first.

## M16 — abstention + honesty calibration (controls 100%, reasons named)

- Tests: `cargo test -p lodestar-core --lib abstain` (5 tests: G8
  control goldens with reasons, partial-evidence gate abstention,
  answerable goldens never abstaining, calibration report,
  fail-open contrast).
- What shipped: gate-level `no_match_reason` (names attempted
  rungs) and `abstention_reason` (names the gate cause, strict
  only); composer unknown-symbol gaps carry the attempted rungs;
  collision alternatives file an explicit disambiguation gap
  instead of top-1 guessing.
- CALIBRATION (same milestone): 4 answerable goldens (must serve)
  vs 4 controls (nonsense, missing symbols, empty) plus the
  gate-dropped partial-evidence query. Measured: abstain
  recall=1.000, serve-precision=1.000; every abstention carries
  its reason; fail-open keeps instead. Misroute rate (task-value)
  and confidence (producer self-doubt, uncalibrated by doctrine)
  both reported.
- Floor honesty note: the semantic margin stays keep-all. No
  vector battery exists and stub vectors carry no signal, so any
  "derived" floor would be numerology — deriving it now would be
  calibration theater. The promotion procedure is specified
  (max-control-score plus margin on a real vector battery), not
  executed. Serving nothing on thin evidence is the current floor,
  and it is byte-measured above.
- Battery: frozen empty retrieval already proves 13/13 control
  abstention (M11 re-score, control_abstain_rate 1.0); kill on any
  flip stands.
- Verdict: KEEP. M18 wires the reasons into serving output.

## M17 — cross-language identity: DEFERRED (no sound construction)

- Tests: `cargo test -p lodestar-core --lib xlang` (2 goldens:
  same-name resolution and dependents span Rust + Python with no
  per-language partitioning).
- Evaluation: same-name identity already holds through the shared
  global name index — proven by the goldens with zero new code,
  nothing to ship there. The remaining variants have no sound
  construction: inflected forms provably do not converge under the
  rule engine (M13 probe: reprocess→repres vs reprocessing,
  every context), and case-convention merging (load_item vs
  loadItem) without a labeled calibration set would be guessing —
  false identities are wrong answers, worse than none.
- Verdict: DEFER, explicitly. Reopen bar (all required): a labeled
  cross-language golden set with a precision bar, plus either
  engine lemmas that converge the pairs or a calibrated fuzzy
  matcher with measured mismerge rate; plus a serving consumer
  that needs node identity (none on the roadmap today).

## M18 — CLI + MCP serving (budgets bound, transports as-is)

- Tests: `cargo test -p lodestar --test serve_cmd` (9: T1 verb
  goldens, T8 dual-format byte checks, T6 exit/line/schema/metadata
  matrix, serve handshake, G9 batch-vs-serial identity, unconfigured
  + malformed failures) plus bin unit tests (budget proof:
  500 ms stub source under a 50 ms per-source budget abstains with
  the budget named, fast source merges through, overrun observed).
- What shipped: `init` (idempotent state init), `index` (gated sync
  + JSON report), `explain` (intent + recall + strict gate +
  composer over the synced index, abstentions exit 0 with named
  rungs), `explain-batch` (verbatim serial reuse), `serve`
  (stdio JSON-RPC via the shared dispatcher: tools/list,
  tools/call), one-shot `mcp` (search/symbol/callers). Dual-format
  json|jsonl with byte-identical answers. Serving core additions:
  `init_state`, `file_imports` edge table + reader, `symbol_by_id`,
  public `verify_file` (one verification rule for composer and
  tools).
- Doctrine kept: search/search-batch byte-identical (frozen
  harness untouched — spot-verified, no moves); no second fusion
  (M11 ladder + shared kernel serves; the federation merge is
  proven at the seam for the day a second source registers);
  budgets bound per tool (limits enforced in-process, wall clock
  on sqlite's busy-timeout, timeout/concurrency proven at fan-out
  with stub sources). One known flake (scorecard latency ratchet
  under parallel gate load) re-ran quiet green per convention.
- Verdict: KEEP. Next serving work is a second source (federation
  lights up merge with zero new code) and conceptual answers.

## M19 — watch mode, single writer (kill windows closed)

- Tests: `cargo test -p lodestar-core --lib watch` (9 tests:
  debouncer windows, rename pairing, T7 rename/move/delete
  goldens, kill-before-commit and kill-after-index convergence)
  plus `cargo test -p lodestar --test watch_cmd` (live-fs reload:
  roots persist, hot index follows, explains keep answering).
- What shipped: `watch` core (per-path stability windows,
  removal/modification pairing, settled bursts) and the `watch`
  verb (notify loop, same `run_sync_with` as manual `index` —
  literally the same entry, never a second writer). Cross-process
  writers serialize on the DB and the atomic state files; the
  loop awaits each burst.
- Kill-window fix (found while building): the old commit order
  (index built last) let a kill land manifest-new/index-old
  permanently, since unchanged files never reindex. The order is
  now index → manifest → receipts → states, so `files.json` is
  the commit marker: current states imply a full consistent set,
  anything older re-derives from disk. Two kill simulations pin
  it. SQLite still owns its own rollback; no new machinery.
- G7: serial vs 8-way battery byte-identical (same sha256, empty
  diff, same run sha a9feee0e4d61). T7: live reload persists
  roots and index through edit and delete.
- Verdict: KEEP.

## M20 — visualization, terminal contracts first (single facade)

- Tests: core `tests/graph.rs` (6: module/discovery goldens,
  call-web no-guess goldens, empty-on-unknown, depth refusal,
  rebuild determinism) + `tests/graph_cmd.rs` (4: T1 verb
  goldens, T8 dual-format parse-equal, refusal naming depth) +
  `graph_view` inline (6: staged commit/refusal, wave completion,
  partition invariant, failed-wave refusal, cap parity, gate).
- What shipped: core `graph` module (module graph + call web as
  versioned JSON: `lodestar.module-graph/1`,
  `lodestar.call-web/1`) over the one index both frontends read —
  never two derivations. `modules` + `call-web` verbs (JSON/JSONL
  dual-format, parse-equal). Explicit egui surface (`graph_view`:
  staged `GraphOptions`/`GraphStyle` through `DialogState`,
  `PanePlan` ordering, `PaneWaveUnit` + `run_wave` recompute under
  one `RefreshGate`); the serving path drives those same objects
  (staged depth validation + supervised wave gate per call), so the
  terminal and the future panes share one composition.
- Discipline notes: unknown focus serves empty (verb doctrine
  holds for graphs); ambiguous/external callees resolve null
  (never a guess); depth capped at 8 with a named refusal. No
  score thresholds anywhere in the views — scores are producer
  self-doubt, never served quality (ck heatmap bar deliberately
  not reused). Paint stays out: core is egui-free, the bin links
  `fluent-egui` only (headless; no window, no eframe). Dropped
  during build: layout geometry + plan-order/cancel/handle
  convenience (no in-tree consumer — the rule bans scaffold
  without one); feed cancellation at view level pins partition,
  not a fixed side (instant siblings race the abort; the e2e
  proof stays in fluent-concurrency).
- Cost: serve-path wave is microseconds + one current-thread
  runtime per call (same shape as `index`); bulk bars untouched.
- Battery: serial re-score n=192, nDCG 0.0677, retrieval file
  sha-identical to M11/M19 (0 moves). Gates: `make lodestar-test`
  191 passed, lint clean, smoke 165 passed, fluent-egui suite 167
  passed.
- Verdict: KEEP.

## Inference doctrine: OpenAI endpoint only (binding)
- `fluent-llm` local weight execution (`gguf`, `onnx_config`,
  `onnx_error`, `onnx_session` modules, `factory` LlamaCpp arm,
  `metadata`/`bounds`/`testutil` local views/doubles) now builds only
  under the `local-inference` feature (off by default). Default
  `fluent-llm` is remote-OpenAI-compatible surface only.
- Opt-ins are explicit and documented: `fluent-router` and
  `fluent-onnx` enable `fluent-llm/local-inference` (their default
  builds parse local fleet config and fail open without `ort`;
  execution still needs their own `onnx` feature). No other crate
  opts in; lodestar's closure contains no `ort`/`tokenizers`/
  `gguf` crates and never enables the feature.
- lodestar pins it with `tests/no_local_inference.rs` (source-token
  scan over `src/lodestar` + `src/bin/lodestar`, manifest dep scan;
  proven to fire on a planted violation). Roadmap M24 local design
  IGNORED; M25 re-pointed to OpenAI-endpoint verdicts.

## M27 profile baseline (binding: optimization needs profile evidence)
- Fixture: 10-file deterministic rs corpus (structs + loads +
  callers); query `Item5`; debug binary; same machine.
- Breakdown (2 runs, micros): open_index ~420, intent ~651k/~662k,
  recall ~560, gate ~256, verbs ~111, dependents ~86, compose ~66.
  Intent is ~99% of the query path: cold spacy pipeline per process
  invocation, not retrieval.
- Twin: `bench/results/lodestar-m27.json`. Rule: no optimization
  lands without a profile showing movement in the phase it claims
  (the M6 bypass lesson). No bars changed, no code tuned.
- Concurrency audit: 8-way explain parity + readers-during-write
  validity pinned by `concurrent_cmd` e2e (WAL snapshot + atomic
  state files make staleness honest, never corrupt). Cross-process
  writers still serialize on the DB + atomic renames (M19).

## M8 verify-query paging (audit precondition c, first half)
- Decision: page the verify-by-hash lookup (999 vars/page, safe
  under every SQLite build floor) instead of bounding the store.
  The 100k `too many SQL variables` hard failure dies by
  construction: no statement ever carries more than a page.
- `lookup_live` extracted with explicit page width; single-page and
  one-id-per-page merges pinned byte-identical on the fixture.
  Production constant 999; the paths-filter `IN` clause untouched
  (only ever `SearchFilter::all()` in production — no live failure
  mode there).
- NOT decided (audit: reopened, not pre-decided): whether the graph
  overlay is bought. Exact scan stands; no HNSW built.
- Precondition status for M23/M25: (a) scorecard re-baselined on
  real retrieval, exit 0 twice (n=192, nDCG=0.1940, controls 0/13);
  (b) bars re-derived from measured data (per-class floors, 2x
  latency band + 1.0ms noise tolerance, hand-edit replay guard);
  (c) verify query paged. Remaining: the query-pipeline rework to
  the X>=0.45 / Y>=0.9P-0.8R forward bars (current 0.1940 is
  demo-grade), plus the graph question.
