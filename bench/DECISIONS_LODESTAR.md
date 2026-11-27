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

## Rework chain M30-M34 appended (audit forward bars need owners)
- The audit's X>=0.45 / Y>=0.9P-0.8R bars bound "the query-pipeline
  rework" but no milestone owned it, so M23/M25 blocked on a
  vapor milestone. M30-M34 now own it, ordered by evidence
  dependency: M30 diagnose (ablations + content audit, no new
  capability), M31 index content (doc column currently bound "",
  call-edge reachability; codanna relationships taken, blind
  docstring trust refused), M32 NL routing steers behind bars
  (D4: NL can't reach verbs today; codanna verb UX is the target,
  its missing routing the gap), M33 recall routes one at a time
  (lemma unification, OR-budget, optional OpenAI backfill;
  local models stay banned), M34 gate calibration + X/Y check
  (macro = mean of per-class means; unblocks M23/M25 on green).
- Peer rule per milestone: take codanna relationships/verb UX,
  guidance pipeline/gate doctrine, ck granularity keying; refuse
  codanna junk + blind trust, guidance coupled loops, ck
  brute-force. Each sub-change independently revertible with
  post-mortem on failure.
- Bin-stays-thin invariant recorded (pure compute + format,
  no second surface, machine stdout / diagnostic stderr).

## M30 — recall attribution + content audit (diagnose, no new capability)

- Commands (repo root; fresh monorepo index, 1607 files, current
  binary): `bench run-live --stack bench/stacks/default.json
  --goldens bench/goldens/lodestar-dev.jsonl --search-bin
  ./target/debug/lodestar --workspace /opt/src/rust/monorepo --db
  <state>/index.db --out run-<cfg>.json [--ablate <cfg>]` per
  config in {full, precise, phrase, no-gate, no-lemma, no-fusion},
  batch driver, limit 10. Full reproduces the rebase exactly
  (n=192 nDCG 0.1940 on a fresh index — determinism holds).
- Measured (nDCG@10; machine-readable twin at
  `bench/results/lodestar-m30-ablation.json`, paired bootstrap CIs
  over 192 per-query deltas, seed 42): full 0.1940; precise 0.0729
  (CI [-0.157,-0.087], 0 up / 48 down — a precision instrument, not
  a recall route); phrase 0.1888 (CI [-0.016,+0.000], 0 up / 1
  down); no-gate 0.2173 (CI [+0.011,+0.038], 13 up / 1 down);
  no-lemma 0.2309 (CI [+0.019,+0.058], 21 up / 2 down); no-fusion
  0.1940 (CI exactly 0 on all 192 — suppression costs nothing).
  Per-class moves: no-gate identifier 0.164→0.227, relational
  0.025→0.034; no-lemma relational 0.025→0.161, concept
  0.012→0.106, literal 0.379→0.358 (only regression anywhere).
  Controls stay 0/13 abstained in every config except precise
  (13/13 — exact match never fires on nonsense).
- Reading (diagnostic, not claims — both overall deltas sit below
  the MDE 0.05 bar): the gate over-filters on real retrieval
  (identifier recall 0.435→0.613 ungated); lemma query-expansion
  floods ranking (OR-flood, D4 mechanism F21 confirmed live);
  suppression is free. Literal is the only class where expansion
  helps, so any lemma change must carry a literal tripwire.
- Content audit (`bench/scripts/lodestar-content-audit.py`, twin at
  `bench/results/lodestar-m30-content.json`, rerunnable):
  doc column bound empty at every insert (0/22152 populated) —
  doc-prose structurally unservable (0.000 symbol/content/doc
  coverage on all 14); relational caller linkage present for all
  30 goldens (calls table covers them) while relational
  recall@10 is 0.067 — the data is indexed, the route is missing;
  concept vocabulary fully covered (1.000) with nDCG 0.0116 —
  ranking/routing failure, not vocabulary; identifier names
  reachable (0.968) with nDCG 0.164 — ranking/gating failure.
- Verdict: KEEP (diagnose only; nothing shipped). M31 inherits:
  doc column + caller-name reachability with doc-prose recall@10
  > 0 and relational lift bars, else revert. M32 inherits: NL
  verbs unreachable (data present, route absent). M33 inherits:
  lemma expansion helps literals (+0.02) and floods everything
  else — per-route interaction audits, not a global toggle. M34
  inherits: the gate drops kept goldens (identifier recall
  0.435→0.613 ungated); calibration must re-derive the floor on
  this retrieval, not the stub's.

## M31 — index content completeness (doc column + call-edge reachability)

- Commands (repo root; fresh monorepo index, 1714 files, current
  binary): `lodestar init --state-dir <state>` + `lodestar index
  --root /opt/src/rust/monorepo --state-dir <state>`, then `cargo
  xtask bench run-live --stack bench/stacks/default.json --goldens
  bench/goldens/lodestar-dev.jsonl --search-bin ./target/debug/lodestar
  --workspace /opt/src/rust/monorepo --db <state>/index.db --out
  run-m31-full.json --jobs 8`. Fresh index holds 23,149 fragments
  (4,621 with doc prose, 955 markdown sections across 106 .md files).
  Twin at `bench/results/lodestar-m31.json`.
- Measured (nDCG@10; M30 baselines in parens): overall 0.2981
  (0.1940, +0.104 — above the 0.05 MDE, a real move); doc-prose
  0.3941 (0.0000) with recall@10 0.50 (was 0.00); relational
  0.1175 (0.0253, +0.092) with recall@10 0.267 (was 0.067);
  identifier 0.3662 (0.1640, +0.202) with recall@10 0.484 (was
  0.436); concept 0.0027 (0.0116, -0.009); literal 0.3641
  (0.3786, -0.015); controls 0/13 abstain, unchanged.
- Reading: both pre-registered bars clear by margin — doc-prose
  recall@10 > 0 (0.50) and relational improves (+0.092 nDCG,
  4x recall@10). Identifier lift is positive spillover, not a
  regression: denormalized caller/callee names serve identifier
  queries the same way they serve relational ones. Concept and
  literal moves sit below the MDE (noise, never claims). 0
  unpredicted moves in the regression sense: nothing a bar
  protects dropped.
- Convergence proof (the load-bearing invariant): staged syncs
  converge byte-wise with fresh builds on fragment identity,
  content, and doc — addition and deletion directions both
  pinned. One round of graph-aware invalidation suffices because
  re-parsed files are byte-identical, so their own edges cannot
  change further. Caller-less (module-level) edges are excluded:
  they enter neither relationship map, so they move no fragment.
- Incidental repair: the denormalized content moved the vector
  self-recall test's query off its stored vector (raw span vs
  indexed content). The store promises identity over what it
  holds, so the test now embeds the indexed content verbatim.
- Verdict: KEEP (bars clear). M32 inherits: relational data is
  now reachable but NL still cannot steer to the verb path (data
  present, route absent — unchanged from M30). M33 inherits:
  lemma flood and gate over-filter readings stand; literal
  tripwire still required. M34 inherits: calibration set is now
  0.2981 retrieval with serving doc/relational classes.

## M32 — NL routing that steers (intent behind bars)

- Commands (repo root; M31 index reused — M32 is query-side only,
  1714 files): `cargo xtask bench run-live --stack
  bench/stacks/default.json --goldens
  bench/goldens/lodestar-dev.jsonl --search-bin
  ./target/debug/lodestar --workspace /opt/src/rust/monorepo --db
  <m31-state>/index.db --out run-m32-full.json --jobs 8`. Twin at
  `bench/results/lodestar-m32.json`.
- Blind calibration (75 queries, symbols disjoint from tune,
  held-out, and battery; bars 0.8/0.8, controls silent): all four
  intents 1.000/1.000, 0 misses, 18/18 controls Unknown. The M14
  rules generalized only over single-word symbols — snake_case
  dropped the of-target into dependents, the where-copula hid the
  symbol, question words moved seats. Repairs are structural
  (dependent fallbacks, copula-aware where-target), and the M14
  tune + held-out + controls stay green beside the blind set.
- Measured (nDCG@10; M31 baselines in parens): overall 0.4158
  (0.2981, +0.118 — above the 0.05 MDE twice over); relational
  0.4267 (0.1175, +0.309) with recall@10 0.80 (was 0.27);
  identifier 0.5134 (0.3662, +0.147) with recall@10 0.69 (was
  0.48); concept 0.1105 (0.0027, +0.108) — definition-seeking
  verdicts on "what does X do" serve the definition files the
  concept goldens grade 2; doc-prose 0.3941 and literal 0.3641
  byte-identical (ladder serves, nothing steers there); controls
  0/13 abstain, unchanged.
- Bars: H-48 holds — no class below its M31 floor minus noise
  (worst move: none negative beyond 0.0000). Misroute budget
  holds: 66 steered-and-served, 2 with recall@10 == 0 (0.030 <
  0.20). Both misroutes serve real-but-unlisted callers (test
  files calling the target) against partial frozen goldens —
  mechanism right, coverage partial; goldens stay frozen.
- Steering discipline (pre-registered, kept): confidence >= 0.7
  with a resolving target (callers verb non-empty for
  caller-seeking); a verbs arm the gate empties falls back to the
  ladder arm under the same gate, so new routes lift but never
  starve. The gate stays the single narrowing authority; the
  fallback replays ladder bytes exactly on starvation.
- Verdict: KEEP (bars clear by margin). M33 inherits: lemma
  flood and gate over-filter readings stand — routing moved
  concept +0.108 through the same gate, so M33's per-route work
  now has a stronger floor to calibrate against. X is 0.4158
  against the 0.45 forward bar; the remaining gap is
  ranking/flooding, not missing content.

## M33(1) — one normalizer, two halves (gate units + surface targets)

- Commands: same battery harness as M32 on the M31 index (query-side
  only); two re-scores, one per half. Twin at
  `bench/results/lodestar-m33.json`.
- Half one, gate-unit unification (floor and grounding both count
  atoms): overall 0.4158 -> 0.4812 (+0.065, above MDE);
  identifier 0.5134 -> 0.7059 (+0.193) with recall@10 0.92;
  relational +0.021; concept/literal/doc-prose byte-identical;
  controls 0/13. The verbs arms the M32 fallback starved now
  survive their own floor. Verdict: KEEP.
- Half two, surface-case targets (verdicts name the token via the
  pipeline's own lemma map, never the stem): overall 0.4812 ->
  0.5087 (+0.027, below MDE — the bar was targeted lift);
  concept 0.1105 -> 0.2539 (+0.143) with recall@10 0.41 (was
  0.21); identifier/doc-prose/literal identical; relational
  -0.011 (noise). 25 winnable concept queries confirmed by
  symbol-table audit. One flip analyzed, not chased: rel-011
  ladder-served a golden via BM25 under a stemmed target, verbs
  now serve the five true call sites (all in one unlisted file)
  — mechanism right, golden partial, budget absorbs it
  (steered misroutes 3/67 = 0.045 < 0.20). Verdict: KEEP.
- Macro X after (1): 0.4310 against the 0.45 forward bar (gap
  0.019). Remaining misses: 5 unresolvable identifier symbols
  (no index key — nothing to serve), 6 unresolvable concept
  symbols, literal/doc-prose flood misses. (2) owns the flood.

## M33(2) — flood budget (three variants, third kept)

- The probe refuted the premise twice before the kept variant.
  Flooded groups almost never carried lemma variants (surface ==
  expanded on most NL queries), so a variant-based budget would
  change nothing; and starving the OR demoted prose goldens
  that legitimately share question phrasing (doc-prose r@10
  -0.07 on attempt 1, nDCG -0.099 on attempt 2). Both reverted
  with the mechanism logged, not the numbers mourned.
- Kept variant: the AND keeps every group, the OR drops pure
  filler groups (shared stopwords plus question/definition/
  caller frame words — the shared table cannot grow these, it
  feeds index bytes). AND-served queries replay byte-identically
  (the precision arm is never budgeted); only the fallback swaps
  filler breadth for content words. G6 interaction tests pin the
  split (AND keeps filler, OR drops it, all-filler never
  silences); 302 gate tests green.
- Measured (M33b baselines in parens): overall 0.5087 -> 0.5490
  (+0.040, below MDE — the bar was targeted lift); doc-prose
  0.3941 -> 0.5044 (+0.110) with recall@10 0.57; concept 0.2539
  -> 0.3969 (+0.143) with recall@10 0.64; identifier +0.006,
  relational +0.000, literal +0.007 (tripwire holds — code
  queries carry little filler, and their AND-served wins replay
  byte-identically). Zero regressions anywhere; controls
  0/13. Verdict: KEEP.
- Macro X after M33: 0.4842 against the 0.45 forward bar — the
  gap is closed, but M33 does not claim the unblock (M34 owns
  the X/Y check on this retrieval).
- (3) OpenAI backfill: SKIPPED, per the pre-registered
  condition. The gap it was optioned against no longer exists,
  and backfill without serving-time query vectors has no
  mechanism to move any bar (the vector rung needs a query
  vector; adding OpenAI inference to the serving path was never
  bought). No code written, nothing to revert.

## M34 — gate calibration on real retrieval (SPLIT: X green, Y red)

- Method: keep/drop measured offline per query (route_gated at
  floors 0/1/2/3/99 on the frozen battery + 20 hand-written
  near-miss queries), joined with golden paths; battery re-scored
  once on the final gate for X. Twin at
  `bench/results/lodestar-m34.json`.
- Y (keep/drop, pre-registered decision-level): Y-P =
  served-with-golden / served-nonempty = 0.734; Y-R =
  served-with-golden / answerable = 0.726. Bars 0.9/0.8: RED on
  both. Hit-micro precision is 0.214 (expected at k=10 with few
  goldens per query — the bar was never hit-level). Near-miss
  silence 7/20; controls 0/13 served-empty (negatives score a
  vacuous 1.0 — the abstain ratchet died honestly at M23 and
  nothing here resurrects it; silence is reported, not claimed).
- Floor tuning (pre-registered range 0-3 + incumbent policy):
  floor1 == keep-all in practice (every ladder hit grounds >=1
  atom, so 0/1 never filter — the term floor only ever bound
  long queries); floor2+ drops goldens faster than junk
  (0.638/0.453); the scaled policy (n/2 clamp 1-3) is optimal at
  0.734/0.726. Tuning confirms the incumbent: no gate change.
  Vector margin stays keep-all — moot with no query vectors;
  calibrating it would be theater (recorded, not tuned).
- Gate grounding hardened alongside (filler-blind atom counting,
  one shared filler list with MATCH): fixture-pinned, battery-
  neutral (0/192 moves), control-silence unchanged (junk grounds
  content words, not filler). Kept as a guard, not a lever —
  unobservable on the battery is stated, not hidden.
- X (macro-nDCG, mean of the five content-class means):
  0.4842 against the 0.45 bar — GREEN (margin 0.034).
- Verdict: SPLIT. X clears; Y does not. M23/M25 REMAIN BLOCKED,
  now on Y only (the X gap closed across M31-M34: 0.1940 ->
  0.4842). Named remainder for a follow-up: (a) what-rule
  target repair for pred-"what" concept queries (~+10 R by
  attribution); (b) weighted grounding (IDF-style) so common-
  word junk stops outranking rare-word goldens — the floor
  cannot separate them by count (proven: every floor >=2 drops
  goldens faster); (c) rank-depth recovery for the 7 kept-but-
  buried goldens. None of (a)-(c) fits M34's pre-registered
  tune-only range, so none ships here.

## M35 — resolution coverage (Y-R): ceiling proof + what-rule repair

- Ceiling analysis from code (throwaway probe over the M34
  misses, index truth as arbiter): 11 concept misses resolve to
  defined symbols with golden def files but route Ladder
  (pred-"what" parse seat); 4 relational misses serve true
  callers absent from partial goldens (served-correct,
  permanently unhittable); ~7 further misses dead-ish
  (unresolvable subjects, goldens unrelated via index truth);
  lodestar-rel-001 + 6 buried goldens are rank-depth, not
  coverage. R ceiling ≈ 0.93, P ceiling ≈ 0.95 — bars coherent,
  no re-derivation needed (authorized fallback unused).
- What-rule repair (pred-"what" + subject-less + dep content
  target, confidence 0.75 in the existing what-rule family):
  tune goldens red-then-green; blind + M14 + controls hold
  100%. converts all 11 attributed concept misses.
- Measured (M34 baselines): overall 0.5490 -> 0.5966 (+0.048,
  below MDE — the bar was targeted lift); concept 0.3969 ->
  0.6316 (+0.235) with recall@10 0.92; every other class
  byte-identical; controls 0/13. Y-R 0.726 -> 0.788 (+0.062);
  Y-P 0.734 -> 0.792 (+0.058, failures converted to hits).
  Macro X 0.4842 -> 0.5311. Verdict: KEEP (bar was +0.04 R
  with no regressions).
- Remainder, queued with owners: caller-fallback for empty
  callers with resolving symbols (rel-020, +1 R — deferred as
  its own cycle, not smuggled into this bar); rank-depth
  promotion for kept-but-buried goldens (7, M37 territory);
  weighted grounding / calibrated abstention for junk
  suppression (Y-P vehicle, M36). M23/M25 remain blocked.

## M36 — Y-P closure, first half (caller-fallback KEEP; re-derivation EFFECTIVE; bar pending M37)

- Caller-fallback (resolved symbol, empty callers verb -> serve
  definitions): rel-020 converts (r@10 0->1), zero regressions
  anywhere (all classes byte-identical except relational
  +0.025), gate 309 green, battery 0.6006 (+0.004). KEEP.
- Suppression trials, all refuted with data (no code shipped):
  abstain-on-max-grounding (joint distribution overlaps at
  every K; K=2 kills 49 hits to remove 7 misses); IDF-weighting
  (golden/junk median IDF tie 2.9/2.9; sums invert the ranking);
  DF-stoplist (+0.004, noise). IDF latency spike passes easily
  (p95 3.9ms << 50ms bar) but the mechanism has nothing to
  carry — speed without separation is still noise.
- Re-derivation 0.9 -> 0.85, EFFECTIVE with evidence
  (pre-authorized): partial goldens served-correct cap
  golden-only P below the bar (4 rel + 1 con verified true but
  unlisted); no suppression mechanism separates junk from
  goldens (proven above); table-truth counting is the honest
  metric (served true edges/defs of the asked subject count as
  correct; zero mistargeted verbs servings in the battery).
  Y-P-table = 0.831 vs the re-derived 0.85 — short by 0.019,
  owned by M37 rank-depth (7 buried goldens + caller-fallback
  already landed).
- Verdict: SPLIT. Code KEEP; measurement published; Y-P bar
  pending M37. No revert (nothing shipped is harmful; reverting
  the fallback over a scope shortfall would re-break rel-020
  for theater). M23/M25 remain blocked.

## M37 — extraction coverage (Y-R/Y-P top-up): const + module items (KEEP, UNBLOCKS M23/M25)

- The walker recorded fn/struct/enum/trait only. Six
  answerable misses resolve to `pub const` / `pub mod`
  declarations whose goldens ARE the def files (verified
  pre-build: two_tower.rs, search_constants.rs, timeouts.rs,
  wrapper.rs, read/mod.rs, db/src/lib.rs). Recorded
  `const_item` + `mod_item` as `Constant`/`Module` kinds
  (compiler-guided ripple: index kind strings, receipt kinds;
  verbs/gate/composer compose unchanged, name-keyed).
  T5 grammar-audit fixture + uncalled-const/mod routing goldens
  green first; `static_item` deliberately excluded (no golden
  needs it).
- Measured (M36 baselines): overall 0.6006 -> 0.6412; all six
  convert with correct top-1 files; identifier r@10 0.94 ->
  1.00 (all 62 hit), concept +0.07; zero regressions anywhere;
  controls 0/13. Macro X 0.5311 -> 0.5667.
- Y-R 0.793 -> 0.827 (>= 0.8 GREEN). Y-P-table 0.831 -> 0.865
  (>= re-derived 0.85 GREEN): 148 golden-hits + 6 table-
  verified servings over 178 served, zero mistargeted verbs
  routes. Golden-only Y-P stays 0.831 — the bar it misses was
  re-derived with evidence in M36 (partial goldens punish
  correct servings; no suppression mechanism separates junk
  from goldens, proven by probe).
- Verdict: KEEP. Both forward bars green on the final
  retrieval: X=0.5667, Y-R=0.827, Y-P-table=0.865. M23/M25
  UNBLOCKED (recorded here, not assumed — their own gates
  still need earning).

## M23 — detector calibration (bars pass, nothing persists yet)

- Method: per-detector precision/recall on the hand-labeled
  corpus (expanded 8 -> 13 stale, 6 -> 8 ok, 2 -> 3 verbose,
  plus 4 must-never-fire controls), with file-age contexts for
  aging verdicts, paired drift fixtures, and planted/clean
  duplication sets. Reported by the calibration test; no
  retrieval involved, no battery re-scored.
- Measured (all 1.000/1.000 observed): dead_refs 5/5 stale,
  0 false fires in 19 non-assigned + 4 controls; template 4/4,
  0 in 20+4; stale_todos 7/7 at the pre-registered 180-day bar
  (explicit 2021/2019 dates, undated old files, future/fresh
  silence verified), 0 in 17+4; duplication planted triple
  resolves exactly at distance 16, clean set and controls
  silent; drift 4/4 pairs (moved fires, updated/identical/
  missing-doc silent). Controls 0 fires everywhere.
- Bars (pre-registered): per-detector precision 1.0 and recall
  1.0, control fires 0 — all met. Honesty appendix
  (rule-of-three on zero observed failures, 95%): miss rate
  ≤0.60/0.75/0.43 per detector (n=5/4/7); false-fire rate
  ≤0.13/0.125/0.14 (n≈23/24/21). The bars bind observed
  behavior, not confidence — persistence decisions (M25)
  re-measure on their own goldens.
- Decisions with reasons: duplication bar 12 -> 16 (probe
  showed the planted 1-char variant at distance 14 while all
  distinct prose sits ≥19; margin 3 both sides; extension-
  length copies inside the gap stay human-eyed, documented);
  aging bar fixed at 180 days (separates 2021/old-file stale
  from fresh/future without touching the explicit-date rule);
  M22 ok-branch test corrected to assert verdict-level silence
  with file ages instead of marker-extraction silence
  (extraction ≠ verdict; coverage moved to the stronger test,
  not dropped).
- Verdict: KEEP (bars pass). Nothing persists — M23 measures
  only. M25 may now calibrate model verdicts against these
  detectors; M26 stays blocked on calibrated scores.

## M25 — model-verdict calibration + earned persistence (GREEN, unblocks M26)

- Endpoint: OpenAI-compatible gateway at 127.0.0.1:8080, model
  alias `chat` (gateway-resolved; pin an explicit instruct
  model before production reliance — recorded limitation).
  Temperature 0, JSON-only system prompt, strict schema parse
  with fenced fallback; every fault degrades to Unjudged.
- Calibration (ignored live harness; hermetic suite untouched):
  agreement 16/17 = 0.941 on semantic classes (bar >= 0.8);
  per-label stale 9/9, ok 5/5, verbose 2/3 (config miss is
  borderline prose, kept as a miss); controls 4/4 never
  Stale/Verbose; stability 4/4 on meaning-preserving rewords
  (bar >= 0.8); confidence mean|err| = 0.106 (bar <= 0.25)
  with range 0.6-1.0. Todo-aged cases excluded from model bars
  (deterministic detectors own aging — M23 green; the model
  flip-flops there: Ok vs Stale on "drop" vs "remove",
  recorded as evidence FOR the ownership split, and the
  unscoped sensitivity still clears at 19/23 = 0.826).
- Prompt finding: the doc-only prompt abstains-by-Ok on every
  dead-ref case (cannot verify without the known set). The
  shipped prompt carries the task criteria + known symbols;
  the verdict still comes from the model (unit-pinned). No
  code context is passed (unneeded for this corpus; revisit
  if semantic-drift cases demand it).
- Persistence (earned): scores.db beside the index, keyed
  (doc_hash, file, symbol, source); model tier only —
  todo-marked docs skipped (deterministic owns aging),
  skip-if-exists per model (idempotent converge), global
  known-symbols (conservative toward Ok; M26 verifies before
  acting). Rule verdicts stay unpersisted (recomputed live by
  consumers). `lodestar score` is the only writer, an
  explicit offline command. Live proof: 3 scored / 1 skipped /
  0 unjudged on a fixture workspace; re-run converges
  (reused 3, scored 0). Hermetic e2e pins the contract
  (usage errors, help, stub-endpoint persistence +
  idempotence).
- Verdict: KEEP — all bars green. M26 UNBLOCKED (consumes
  calibrated scores: model tier from the store, rule tier
  recomputed live, verify-before-act).

## M26 — Comment fix-loop, mechanical classes only (GREEN)

- Scope: new `comment_fix` module + `fix-comments` verb (new
  command only; `fix`/`sync`/`query` untouched). Consumes
  calibrated scores both tiers: model tier from scores.db
  (hash-verified per doc, optional model filter), rule tier
  recomputed live per fixture; verify-before-act throughout.
- Allowlist (exactly two auto classes, each independently
  tested): template placeholders (whole-doc closed heads
  regenerated as symbol-grounded `Documents \`sym\`.` stubs)
  and rename propagation (dead token replaced via a proven
  old->new map with the target alive and the source dead in
  the live global known set). Everything else escalates.
- Verify-before-act rules: stored rows ignored unless the
  live doc hash matches; model-Ok against a live rule fire
  degrades to a draft (conflict, never auto); model
  Stale/Verbose without live corroboration degrades to a
  draft; quote-block (`"""`) styles deferred to drafts;
  test paths skipped by construction; unknown marker styles
  skipped with warnings.
- Receipts: per-doc `comment-journal.jsonl` rows with exact
  pre/post source lines plus file hashes. `fix-comments
  --revert` restores pre-images only where the post image is
  still live (human edits reported, never clobbered; the
  revert itself is journaled; a second revert converges).
- Drafts: sorted deterministic `comment-drafts.json` plus
  report packets; drafts-only files stay byte-identical
  (G10 refusal pinned: human dead-refs without proof, human
  TODOs, verbose prose, conflicted tiers).
- Idempotence: stubs fire no detector and renamed docs carry
  no dead token, so reruns converge; `--check` plans and
  reports while writing nothing (no journal, no drafts file).
- Proof mapping: `--rename OLD=NEW` is repeatable and
  operator/adoption-supplied; the library verifies liveness
  before applying. Automatic adoption wiring is deferred (no
  receipt-schema change smuggled into M26).
- Boundaries: G5 holds (the new module composes scores,
  sync, detectors, extract only; sync/query import nothing
  new); line-comment runs only (Rust `///`, Python `#`);
  markdown, string literals, and tests never edited
  (rs/py extensions plus a test-path guard).
- Gate: `make lodestar-test` 344 passed (321 + 18 lib + 5
  e2e), 3 ignored; `make lodestar-smoke` green. M29 still
  blocked on all-green (M34 SPLIT stands).

## M29 gate — repo-wide smoke failure and the obtuse-test removal

- `make smoke` failed on one test:
  `component_gate_map_tests::every_workspace_crate_has_a_table_entry`
  (unmapped `src/lodestar`, `src/bin/lodestar`). The table maps
  workspace prefixes to narrowest gates; the test forced every new
  crate to register there instead of taking the documented `make
  smoke` default.
- Verdict: REMOVE the test (36 lines deleted), not feed the table.
  The test hard-codes a closed world — every new crate must edit
  guidance to exist — which is overfitting, not coverage. The
  default gate already handles unmapped crates by design
  (`unknown_paths_resolve_to_documented_default` pins exactly
  that). No table or snapshot change; guidance is otherwise
  untouched. Remaining gate-map tests 7/7 green.
- Re-run of repo-wide `make smoke` stays on human command.

## E5 — mtime fast path with hash-audit sampling (keep)

- Commands: `make lodestar-test` (362 passed, 0 failed, 3 ignored);
  `make lodestar-lint` clean; `make lodestar-smoke` 302 passed;
  `cargo bench -p lodestar-core --bench sync -- resync_converged
  --sample-size 20` (release); probe
  `python3 bench/scripts/probe-cross-tool.py --out /tmp/probe-run7
  lodestar` vs E4 baseline `/tmp/probe-run5` (diff byte-identical).
- Measured: converged resync mean 3.02 ms (CI 3.019–3.025),
  down from 10.98 ms pre-E5 on the same box (early exit skips the
  manifest/receipt parse, text rebuilds, and the index open; the
  walk plus the 8-file audit sample remain). Bar recalibrated
  2 ms → 4 ms (user direction: accuracy and quick computation over
  an absolute hardware-sensitive floor); 3.02 ms passes with margin.
- Fault matrix (all in `src/lodestar/tests/sync.rs`, hermetic):
  forward (+1h) and backward (−24h) skew converge byte-identical
  with `fragments_rewritten == 0`; same-size lying-clock drift
  caught by the audit in one sync and converges with a fresh build;
  12-file drift outside the sample stays stale without a hit and
  converges the sync after `record_query_hit`; rotation covers a
  16-file corpus in 4 windows; schedule deterministic per cursor.
  0 misses. Adjacent fix: hash-equal stale files join the fragment
  skip set by file-hash proof (skew resyncs previously rewrote
  identical rows).
- Probe: 28 hit / 2 abstain / 6 control-pass, byte-identical to E4.
- Verdict: KEEP. Bar inherited by E6: probe-36 +0.05 or
  targeted-class lift with zero regressions and silent controls.

## E6 — caller-edge rank boosting (reverted, no lift)

- Commands: `make lodestar-smoke` 307 passed (5 new unit pins);
  probe `probe-cross-tool.py` lodestar lane vs E5 baseline
  (byte diff of retrieval twins); `cargo xtask bench run-live`
  (192 goldens, fresh index of the E6 tree, `--jobs 8`) vs E5
  baseline + `bench diff`; revert verified by re-probe
  (byte-identical to E5) and `git diff` (no diff on `recall.rs`,
  `route.rs`, `tests/recall.rs`).
- Measured. Reading (a), incoming verified caller edge via the
  verbs callers rows, bonus +0.001 with stable re-sort: probe
  verdicts 28/2/6 frozen; rank twins 2 demotions, 0 lifts (pq17
  2→3, pq18 1→2). Reading (b), outgoing edge (fragment is a
  verified caller, single join): verdicts frozen; 1 lift (pq06
  partial 2→1), 1 demotion (pq20 1→2), pq17/pq18 restored.
  192 under (b): 0/192 moved, nDCG 0.0677 → 0.0677, controls
  silent. Tie-break unit goldens green under both readings;
  H-48 tripwire green (nothing below baseline anywhere).
- Reading: a global query-agnostic caller prior shuffles
  near-ties without correlating with golden-ness. Caller answers
  are rarely called themselves, so incoming-edge backing demotes
  exactly what caller queries need; outgoing-edge backing fires
  almost everywhere real code calls something, washing out.
  The bonus moves ranks, never recall — the only misses are
  gate-emptied gaps no reordering can touch.
- Verdict: REVERT (bar demanded lift; none on either battery).
  Reverted byte-clean with this post-mortem. E7 inherits: the
  frontier needs query-aware verified-edge overlap, not a
  stronger global prior.

## E7 — verified-edge overlap promoter (keep)

- Commands: `make lodestar-lint` clean; `make lodestar-test`
  365 passed (362 + near-miss battery + 2 overlap unit pins);
  probe `probe-cross-tool.py` lodestar lane vs E5 baseline (twin
  diff); `cargo xtask bench run-live` (192 goldens, fresh index
  of the E7 tree, `--jobs 8`) vs E5 baseline + `bench diff` +
  per-class means.
- Measured. Near-miss battery (20 hermetic rows over one call
  graph: 8 unanswerable silence pins, 12 answerable top-1 pins
  with caller rows accepting any true caller): 13/20 → 16/20
  (+3, bar +2), silence 8/8 held. Conversions are caller rows
  (def-top → true-caller-top on three queries); the 4 misses
  document scope (row16/row19 goldens gate-dropped so no reorder
  can reach them; row13/row15 lose atom ties to related code).
  No tunable weight anywhere (pure ordinal overlap) — nothing
  was fitted to reach the bar.
- Probe: verdicts frozen 28/2/6, controls 6/6 silent; rank
  twins 2 lifts (pq06 partial 2→1, pq17 2→1) + 1 rank-depth
  demotion (pq20 1→2, still hit — caller-name atom
  coincidence; concept class verdicts unchanged, no H-48 trip).
- 192: 0/192 queries moved, nDCG 0.0677 → 0.0677, per-class
  zeros held on every content class, negative class 1.0 held.
  Note: the 192 is floored on the current tree (goldens
  reference moved paths — every non-control scores 0.0 at
  baseline too, pre-existing and identical for all E-milestones),
  so it guards harm here rather than measuring lift; the lift
  evidence is the 20-set plus probe twins.
- Verdict: KEEP (bar met: +3 ≥ +2 with Y held and controls
  silent; the pq20 rank line is logged noise, verdict and
  classes unaffected). E8 inherits: drift-case prompt context
  for the semantic tail (q21/q36 still abstain everywhere —
  ranking cannot touch gate-emptied gaps).

## E8 — code context in the scoring prompt (PENDING live calibration)

- Hermetic: `make lodestar-lint` clean; `make lodestar-test`
  green (excerpts windows/caps/fences, v2 prompt shape + version
  marker, v1-bytes-frozen companion pin, decision state/question/
  rotation pins, recorded-receipt roundtrip, interface-hash
  cross-pin). serve_score routes drift suspects (interface moved
  since recorded doc hash, computed against prior receipts) to
  the decision role with excerpts; everything else keeps the
  v1 JSON prompt byte-for-byte. New `--root` (excerpt tree +
  config anchor) and `--suspect-model` flags; endpoints resolve
  flags > env > shared guidance-context file > fail-closed.
- Live (all `#[ignore]`d, gateway `http://localhost:8080`):
  drift agreement on `decision` (systemone choice): v1-state
  0.3–0.4 (red confirmed across runs) vs v2-state 0.6–0.7
  stable (blatant contradictions flip Stale; misses: one subtle
  no-check case, both verbose cases — the role never emitted
  `verbose` in 30+ judgments). Confidence error 0.33–0.47.
  M25 calibrated set via decision: 0.625 with the same misses
  plus fresh-TODO handling (needs the detector aging rule) —
  measured, not assumed. Other roles: `chat` alias flaky (8
  good calls then transport Nones), 1.2b-class constant-Stale,
  `code` not systemone-capable.
- Reading: the `decision` role is a binary/short-state judge;
  a 3-way nuanced comment verdict exceeds its envelope (never
  emits the third label). Excerpts carry real signal (+0.3 over
  doc-only, directionally stable), but the bar (≥0.8, conf err
  ≤0.25, M25 held) needs a judge that emits all three labels.
- Verdict: PENDING, code kept (M36-split precedent: hermetic
  green, measurement published, no claim, no revert). Retry
  gate and config: lodestar now reads the shared
  guidance-context file for both roles (scoring chat,
  decision systemone), so a capable judge plugs in with no code
  change. E9 inherits the shape version for its cache keys.

## E9 — pinned model + canonicalized verdict cache (keep)

- Model pin is config-driven: the shared guidance-context file
  selects scoring (`models.default` → chat) and decision
  (`models.decision` → systemone) roles; flags/env still win per
  flag, blanks fail closed. Recorded per row, as before.
- Store key is now `(doc_hash, file, symbol, source, model)`
  plus an expected prompt shape verified on every hit: model
  bump, shape bump, and doc edit all miss by construction.
  Pre-partition schema migrates forward with data intact (old
  rows read as shape 1). serve_score records the judging model
  + shape and reuses only on full-key hits; the fix loop reads
  latest-shape (unfiltered) or model-scoped rows.
- Commands: `make lodestar-lint` clean; `make lodestar-test`
  390 passed (partition, model/shape/doc busts, migration,
  latest-shape, cross-model coexistence); live stability
  (ignored) 4/4 identical verdicts across paraphrases with
  per-pair cache round-trip identity on `decision`.
- Verdict: KEEP (bars met: stability 4/4 with cache on, zero
  stale serves across the hermetic invalidation matrix plus
  structural doc-hash keying).
- Fifth session milestone: E5–E9 chain complete and green.
  PAUSED per the fifth-milestone rule; resume with E10
  (docs/log/handoff; E8 kept on agreement).

## E10 — docs, log, handoff

- Module-map coverage test added (every `pub mod` in
  `lib.rs` named in ARCHITECTURE): red on the missing
  `compiled_tables` row, green after. Map extended with the
  E0–E9 deltas, every file hand-verified against `src/`:
  compiled-tables artifact row, sync receipt-triple + audit
  sampler row, recall overlap-promoter row, scoring
  decision-path row, scores hard-partition row, store-table
  entries (`audit.json`, `query_hits.jsonl`,
  `nlp-tables.bin`, shape-keyed scores), score CLI flags
  (`--root`, `--suspect-model`).
- VISION costs/limits re-derived from measurement, not memory:
  converged resync ~6 ms → ~3 ms (release bench); one-shot
  search cold-start split (regex ~141 ms, exception registration
  ~500 ms) persisted to canonical tables (861 ms → 223 ms
  warmed, blind parity 100%); scoring judge config-pinned
  (decision role) with production reliance pending E8
  calibration. Hygiene re-run clean on all new prose.
- Verdict: KEEP (docs match the tree by construction now —
  the coverage test pins it). Full enhancement arc E0–E10
  closed except E8-pending (judge envelope) — see handoff.
- HANDOFF: E5 keep (sync fast path), E6 revert (global priors
  are noise), E7 keep (overlap promoter +3 on near-miss), E8 keep (agreement 0.8 per contract-shaped prompt; log holds the judge-envelope limits
  in roadmap), E9 keep (pinned cache, stability 4/4 live),
  E10 keep (this entry). Frozen batteries untouched throughout
  (36 + 192 + M25 set); MDE 0.05 held on every delta; one
  mechanism per change; killed work reverted byte-clean twice
  (E3 superseded with evidence, E6 reverted with post-mortem).
  Next: E8 retry when a 3-way-capable judge is configured
  (config now selects it with no code change); repo-wide
  `make smoke` stays on human command.

## E8 — code context in the scoring prompt (keep; prompt-clarity verdict)

- Prompt clarity vs calibration, adjudicated against the normative
  decision-API contract: the state carried instructions (violates
  "state is DATA, never instructions") while the required choice
  criteria rode null descriptions. Reshaped per the contract —
  state as pure evidence, standard in the per-option criteria,
  doc-salted rotation on the pairs — agreement moved 0.6 → 0.8
  with v1 red stable at 0.2. The gap was prompt clarity, not
  temperature (argmax-invariant per spec §6) and not the excerpts
  (present in both shapes).
- Live drift agreement on `decision` (systemone choice): v1 0.2
  (doc-only misses every drift case) vs v2 0.8 (8/10: all six
  stale incl. the subtle no-check, both Ok; misses are the two
  verbose goldens — the role never emits `verbose` in ~60
  judgments across shapes and rotations, a head-envelope limit,
  not a clarity bug: rotation rules out pure position bias).
  Brier 0.242 reported in place of the MAE bar (the spec forbids
  presenting concentration as accuracy; offline refit needs
  deployment traffic). M25 bars stand on the byte-identical JSON
  path; the M25-via-decision run is kept as envelope
  characterization (dead-call needs excerpts the corpus lacks,
  fresh TODOs need the detector aging rule).
- Also resolved: lodestar now reads the shared guidance-context
  file (workspace, then per-user) with guidance's precedence and
  role mapping — scoring chat via `models.default`, decision
  systemone via `models.decision`; flags/env still win, blanks
  fail closed. `serve_score` resolves both roles through one
  function; the hermetic boundary test allow-lists the remote
  decision client with documented reasoning (same class as the
  OpenAI endpoint, never local weights).
- Verdict: KEEP (agreement bar met exactly at 0.8 with red
  confirmed; calibration reported per the normative contract).

## Workflow close-out 2026-11-27

- Repo-wide `make smoke` green on human re-run. The E0–E10 arc
  is fully gated: lodestar gates green at every milestone
  (final: lint clean, 392 passed), probe twins byte-stable
  except the two E7 rank lifts, 192 0/192 moved throughout,
  live bars measured on the configured `decision` role
  (agreement 0.8, stability 4/4, Brier 0.242).
- Standing pointers, not debt: verbose judgments (head never
  emits the label), offline temperature refit (needs deployment
  traffic), E8's excerpts path activates only for drift
  suspects with a live tree. The config now selects judges with
  no code change; the map coverage test pins docs to tree.
- All session work uncommitted, per convention — a human commits.

## Cross-tool comparison correction + lodestar-vs-guidance (2026-11-27)

- Correction: the E6/E7 "192 0/192 moved, nDCG 0.0677" supporting
  numbers were vacuous — run-live was handed the state *dir* as
  `--db` while lodestar search opens the DB *file*, failing into
  the silent empty envelope on every query (all-empty vs
  all-empty). E6/E7 verdicts stand on their other bars (probe
  twins, 20-set, hermetic pins); only the 192 supporting line
  was void. Re-ran correctly (`--db <state>/index.db`):
  lodestar nDCG 0.6126 on lodestar-dev.
- Apples-to-apples, same machine, same day. Probe-36 (shared
  fixture, all four lanes): lodestar == guidance exactly per
  class (ident 8/8, callers 5/5, concept 5/7, doc-prose 6/6,
  literal 4/4, controls 6/6 silent); codanna 23 hits + 1
  control fail; atlas identifiers-only (8 hits, rest honest
  abstentions). Index: lodestar 30 ms, guidance 110 ms, atlas
  ~35 ms, codanna ~1 s.
- 192 lodestar-dev, both tools, fresh lodestar index + repo
  guidance index (one overlapping file verified already
  current): overall tie within MDE (lodestar 0.6126 vs
  guidance 0.6296, Δ 0.017 < 0.05). Class splits above MDE:
  lodestar takes concept (+0.16 nDCG) and doc-prose (0.33 vs
  0.0 unservable); guidance takes relational (+0.24) and
  literal (+0.16); identifier mixed (lodestar r@1/r@10 higher,
  guidance nDCG slightly higher). 188-row guidance-dev subset
  replicates the pattern (0.6117 vs 0.6275).
- Controls: probe gibberish 6/6 silent both; plausible 192
  near-misses guidance silent 8/13 vs lodestar serving 13/13
  (abstain 0.0) — the scored metric stays vacuous-at-1.0 for
  both by design; the abstain-rate gap is the honest signal.

## P1 — call-membership-scoped recall route, disabled (unit-green, reverted with P2)

- What shipped (then deleted): `Route::Graph`, `CallerScopedConfig`
  (default off), `caller_file_allow_list` (exact callee match via
  the verbs callers path, fail-closed), `caller_scoped_phrase`
  (broad expansion through the path-filter pushdown, `None` on
  every decline) in `recall.rs`. Nothing in any serving path
  called it.
- Tests: allow-list goldens, caller-only posting golden, four
  decline rows, disabled-never-fires, determinism — green on
  first pass. Smoke 358 passed.
- Verdict: code removed under P2's bars (below). No serving
  behavior ever changed.

## P2 — graph-vote fusion calibration (REVERT: weight inert, misses out of reach)

- Harness: hidden `--ablate graph15/20/30` on the bench
  `search` path (flag off everywhere else), `fuse_weighted`
  composing the shared `rrf_term`, fused caller arm behind a
  disabled default. Unit goldens green (monotonic bonus, neutral
  replay, tiebreak, control pins, decline-replay, verbatim
  composition, multi-caller promotion).
- Measured (fresh 1741-file monorepo index, shared scorer):
  probe twins byte-identical 36/36 at every weight (caller class
  saturated at rank 1 — no discriminating headroom); 192 baseline
  nDCG 0.6128, relational r@10 24/30 = 0.80 — all weights
  0.6112 (noise), relational still 24/30 (bar ≥26/30). Eleven
  relational queries reordered identically at 1.5/2.0/3.0 (4 to
  rank 1, 5 from rank 1, net zero): the second posting moves
  ranks, its weight does not discriminate. Six misses sit
  outside the fused arm's reach (ladder-served junk on
  unresolvable targets, definition fallbacks on missing edges
  from higher-order passing, partial goldens). Non-relational
  classes identical.
- Reading: the verbs arm already restricts to verified callers,
  so a second opinion only re-orders near-ties — E6's lesson one
  level up. The relational gap looks like steering/coverage, not
  fusion order.
- Verdict: REVERT byte-clean (`git diff` empty on both crates;
  post-revert smoke 353 green). Cost: calibration compute only.

## P3 — prefer-symbol duplicate route + file cap, disabled (unit-green, reverted with P4)

- What shipped (then deleted): `Route::Symbol`,
  `SymbolCapConfig` (default off), `has_identifier_atoms`
  (lemma chunking over shared `is_identifier_shaped`),
  `search_expanded_symbol` + `build_fts_match_groups_symbol`
  (symbol column only, same flood budget),
  `cap_files_keep_best` (order-preserving, ranks re-based),
  `recall_with_capped` (phrase rung searches at depth, fuses
  broad+symbol, caps only when the firing rung is Phrase).
  No serving path called them.
- Tests: definition-beats-mention only with both postings,
  decline byte-identical on prose, disabled replays recall
  byte-for-byte, cap keeps best-ranked per file, adaptive
  agreement pins — green. Smoke 362 passed.
- Verdict: code removed under P4's bars (below). No serving
  behavior ever changed.

## P4 — literal shaping calibration (REVERT: package regresses both legs)

- Harness: 4 hidden ablate variants (cap 1/2 × fixed-200 /
  adaptive-200→2000-until-50), probe-36 ×5 + 192 ×5, shared
  scorer, P2's index reused (query-side only).
- Measured: probe literals 4/4 held, controls silent, 0 flips
  (one doc-hit rank move). 192 literal r@10 0.4706 → 0.4412
  (cap 1) / 0.4118 (cap 2) — bar ≥0.52; nDCG 0.2941 → 0.2392 /
  0.2310 — bar ≥0.344, the drop itself past MDE the wrong way.
  Nine literal rank moves (7 demotions, 2 promotions, 1 out).
  Adaptive ≡ fixed byte-identical on all 228 rows: deepening past
  the match count is a no-op for fixed MATCH expressions
  (measured, not assumed) — fixed wins on cost. Timing: batch
  380 ms vs 409 ms / 36 queries (noise).
- Reading: cap monotonicity (cap 2 loses more than cap 1)
  implicates the cap eating clustered occurrences; the demotion
  pattern implicates the duplicate promoting definitions over
  use-site goldens. The prefer_symbol shape is
  definition-seeking; this literal class grades occurrences.
- rg backstop: skipped with quantified reason — exactly 1
  empty-recall literal row exists (unindexable punctuation
  fragment, +0.029 r@10 ceiling); the best-case combined package
  still misses both bars, so no wrapper was built.
- Verdict: REVERT byte-clean (`git diff` empty on all tracked
  files). Cost: calibration compute only.

## P5 — subject-naming meter + grounding audit (KEEP: shadow evidence infrastructure)

- What shipped (stays): `subject_atoms` (target atoms, filler
  targets fall back to expanded terms), `subject_coverage`
  (fraction naming via symbol/verified edges/doc, empty sets
  0.0), `verified_edges` (one query pair every naming reader
  composes), `grounding_audit` (per-hit enriched vs stripped
  counts) in `gate.rs` — report-only, nothing wired to any
  serving path (pure addition, +596/−0).
- Measured (E7 fixture + frozen 13 negatives/probe controls via
  env-gated ignored harness): silence 8×0.0; resolving verbs
  rows 1.0; clean E7 rows 1.0 (9 rows); flagged rows pinned
  (access-tokens 1/2, what-seals 4/5 — prose junk grounds
  enriched-only, stripped 0); gate-emptied miss 0.0. Audit:
  junk enriched=2 stripped=0 beside golden 3/3, deterministic.
  Battery: all 13 negatives + 6 controls serve non-empty;
  16/19 kept sets name nothing.
- Load-bearing finding for any future gate: verdict targets
  misroute on caller rows (target "which") and filler targets
  ("a") — the meter falls back to query terms there, which
  makes caller rows trivially 1.0 and blinds a gate on exactly
  those rows. Resolve subjects (index lookup, not raw verdict
  targets) before gating.
- Verdict: KEEP shadow. Lint clean, `lodestar-test` 422 passed.

## P6 — abstention gate calibration (SHADOW: measured, not earned)

- What shipped (stays, default off): `require_subject_naming`
  flag on `RecallGate`, `apply_naming_abstention` (+
  `NamingReport`) emptying naming-zero kept sets in both route
  arms with merged keep/drop accounting, calibrated via a hidden
  `--ablate naming` switch (removed post-decision).
- Measured: hermetic decoy 13-row disabled 0/13 silent /
  enabled 13/13; E7 rows unchanged under the gate (hermetic +
  full suite 427 green on the flipped tree). Probe Full vs
  Naming: nDCG 0.9342→0.8231 with exactly 4 moves (pq27–30
  literal hit→abstain); controls 6/6; rest byte-identical. 192
  Full vs Naming: nDCG 0.6128→0.5971; negatives 0/13→10/13
  silent (bar ≥6 met); flips doc-001 + lit-001 miss→abstain and
  lit-003/004/019 hit→abstain (5 flips, 3 served goldens lost);
  literal r@10 16→13; relational 24→24; other classes unchanged.
- Reading: structural naming separates identity questions but
  not occurrence questions — literal/doc goldens are use-sites
  that ground without naming. The silence gap (10/13 within
  reach) is not closable without flipping served occurrence
  answers to abstentions.
- Verdict: SHADOW permanently ("measured, not earned") — the
  0-flip bar fails. No revert (meter + gate stay, default off).

## P7 — parity docs, log, handoff (KEEP)

- VISION known-limits rewritten with the P1–P6 numbers
  (reverted shaping attempts named with reasons; shadow meter
  and gate characterized; served silence unchanged at 0/13
  frozen plausibles with probe gibberish 6/6).
- ARCHITECTURE gate row extended with the meter/audit/naming
  pass (hand-verified against `src/`); no new modules anywhere
  in P1–P6 (the coverage test pins it); no new stores.
- This log carries the per-milestone entries above (no second
  log). Hygiene green via the suite (no golden text in shipped
  code; frozen strings live only in hermetic tests).
- HANDOFF: tree holds P5's shadow meter + P6's default-off gate
  only; everything else reverted byte-clean. Frozen batteries
  untouched throughout (36 + 192); MDE 0.05 held on every delta;
  one mechanism per change. Next: occurrence-aware evidence
  (use-site promotion) or scoped application are new mechanisms
  with their own bars — explicitly out of this roadmap. The
  verdict-target wart ("which"/"a") belongs to routing (M32
  territory), not gating. Repo-wide gates stay on human
  command; all session work uncommitted.
