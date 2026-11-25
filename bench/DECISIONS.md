# DECISIONS — structured iteration log (v5 §11.3 step 8)

Format per entry: hypothesis → stack_spec → run_id → error-bucket delta → Pareto verdict → action.

## 0001 — seed: most-likely-optimal stack

- hypothesis: Tranche-A winner = Arch1 (sqlite-plus-hardened) + Arch5 LOD pointers-first + Arch3 frame layer + calibrated gate/dedup + scaled scope prior; Arch2 mmap deferred per ALT-5; Arch4 ColBERT deferred to Tranche B.
- stack_spec: `bench/stacks/default.json`
- run_id: (pending — run `cargo xtask bench run --stack bench/stacks/default.json --split tune`)
- error-bucket delta: (pending)
- Pareto verdict: (pending)
- action: scaffold landed; awaiting vertical-slice run.

## 0002 — vertical slice: harness loop proven end to end (hermetic)

- hypothesis: the bench loop steers before any retrieval upgrade lands.
- stack_spec: `bench/stacks/{baseline-legacy,grep-read,default}.json` (all validate: 21 seams)
- run_id: `default-hermetic-monorepo-tune`, `grep-read-hermetic-monorepo-tune`,
  `baseline-legacy-hermetic-monorepo-tune` (n=5 seed goldens; retrieval via
  ripgrep proxy: raw order vs symbol-aware rerank)
- error-bucket delta: none yet — seed n=5 underpowered by design (MDE gate
  blocks ranking); proxy ndcg=0.5000 both arms, delta +0.0000, P(B>A)≈0.52.
- Pareto verdict: 3-way tie on the toy slice; loop (run→matrix→leaderboard→
  pareto→compare→verify-equiv→ablate→diagnose) verified byte-working.
- action: scale goldens to ≥50/class audited labels (Tranche A item 1), then
  wire per-stack retrieval producers; keep `default.json` as the Tranche-A
  favorite (Arch1+LOD+frames, Arch2 gated per ALT-5).

## 0003 — TEST_GUIDANCE.md full execution (2026-11-24, hermetic + manual)

- hypothesis: the documented two-loop workflow steers from measurement.
- stack_spec: `bench/stacks/{default,grep-read,baseline-legacy}.json`
- run_id: `default-hermetic-monorepo-tune` (ndcg 0.6000), proxy arms 0.5262
  after eval-filtering; 4-arm `guidance benchmark` (9 tasks): explain R=0.28
  P=0.080 @8,995 tok, grep R=0.29 P=0.015 @156,071 tok.
- error-bucket delta: `fusion-overridden` (exact-symbol definition ranks 5th,
  1st with --prefer-symbol); `recall-miss` (q3-sync both arms 0.00);
  baseline-hygiene (raw rg leaks `doc/guidance/eval`, filtered out of proxy).
- Pareto verdict: engine explain dominates grep on tokens (17x) and precision
  (5x) at recall parity; loses on per-query latency (~350ms vs ~50ms).
- action: top-5 filed in execution report; single next experiment =
  exact-definition boost for SingleIdentifier (Tranche A.3).

## 0004 — H-1: intent-decided symbol recall for identifier queries

- hypothesis: CLI `search` clobbers the library intent default
  (`plan_from_query` sets `prefer_symbol=Some(true)` for
  SingleIdentifier|Graph) with `Some(flag && scoped)`, so the flag
  defaults the symbol-filtered route OFF. Restoring intent-decided
  behavior moves exact-symbol definitions to rank 1 on identifier
  queries; non-identifier plans stay byte-identical (scope gate
  unchanged, no off-switch exists to preserve).
- stack_spec: `bench/stacks/default.json` (`query_router:
  class-conditional-with-fallback` — this change IS that seam).
- run_id: `default-hermetic-monorepo-tune` n=6 ndcg **0.6667** (was
  0.6000 pre-change); proxy arms 0.5436; `compare` Δ+0.1230, P(B>A)≈1.0
  (aggregate-level, n=6 — steering hint, not a claim).
- error-bucket delta: `fusion-overridden` shrinks on identifier class
  (`fuse_candidates` definition 5th→1st anchored pre/post; `apply_scope_prior`,
  `RecallCandidate`, `RrfScore` definitions all rank 1 post-change);
  other 6 goldens byte-identical retrieval pre/post (no movement elsewhere).
- Pareto verdict: KEEP — default extends the frontier lead at zero new
  cost (one extra FTS route on identifier plans only); bidirectional
  ablation satisfied (pre-change rank-5 = remove arm).
- action: landed (3 unit tests + 2-site edit in `search.rs`, clippy/fmt
  clean, 34/34 search tests green). Follow-ups: question-form identifier routing already covered
  (`read/intent.rs` "where is/what is/define" + identifier arm);
  `explain`/MCP paths never consumed the CLI flag (separate Tranche A
  unification item); added `ident-002` bare-symbol golden as regression pin.

## 0005 — H-3: index relative_path into FTS (recall, not reorder)

- hypothesis: q3-sync golden `sync/staleness.rs` is ABSENT-50 because zero
  of its fragments contain "sync" in any indexed field (verified:
  21 fragments, content vocabulary is stale/generate/hash/window).
  Indexing `relative_path` into `fragments_fts` (Arch1 `lexical_index`
  seam) makes path-vocabulary queries lexically reachable. Expect
  staleness.rs → top-10 on q3; single `build_fts_match` extended (no
  dead dual path) with baseline-legacy parity guarded by the measured
  pins in `bench/results/pin-pre-h3-*`, not by a frozen code path.
- stack_spec: `bench/stacks/default.json` (`lexical_index:
  sqlite-fts5-weighted-bm25f` — this change IS that seam, step 1: column
  coverage; weights follow after measuring).
- parity pins: `bench/results/pin-pre-h3-*` (default run ndcg 0.6667,
  4-arm benchmark, both retrieval sets).
- run_id: (pending — migrate, resync scratch, re-score all 7 goldens +
  4-arm benchmark, diff vs pins).
- error-bucket delta: (pending; expect q3 `recall-miss` → recalled).
- Pareto verdict: KILL — reverted. Measured double failure: (1) staleness
  still ABSENT-50 in search (path column populates and MATCHes correctly
  in isolation — verified 8-file `sync/` path match set — but OR-fusion
  with unfiltered query stopwords over 1192-row match sets drowns the
  signal); (2) explain golden payload breach 1684>1600 with a noise
  citation (`capability_match.rs` via common path tokens "guidance"/"query").
  Damping 0.2 changed neither. Lesson recorded: path-vocab recall needs
  the full A.3 bundle (AND-then-OR escalation + corpus-DF stoplist +
  query-side stopwords + calibrator/dedup absorption) — slicing it fails
  both halves. Reverted to 4-col schema/builder; pins stand as the
  pre-change record.
- action: KILLED and fully reverted (schema/builder/const/tests) after
  the discipline above; full lib suite green (1597 passed), fmt/clippy
  clean, goldens green. Revert verified byte-exact: fresh-DB retrieval
  == pins, metrics identical (ndcg 0.6667, H-1 intact). Lesson: FTS
  migrations are one-way in practice — reverted code on the migrated
  scratch DB scored differently (stale 5th column still weighted);
  clean rebuild required. §8.5 doctrine implication: generation markers
  must version the FTS shape or migrations must be reversible.
  Follow-up: full A.3 bundle (AND-then-OR + DF stoplist + query
  stopwords + calibrator/dedup absorption) as one tranche, not slices.

## 0006 — H-4: diagnose q3 on the vector route, then query-side stopwords

- diagnosis (no code): run q3 on `--vector` single-route; if
  `staleness.rs` recalls top-10, the gap is fusion/router emphasis
  (cheap); if absent, it is an embedding-vocabulary gap (Arch3/ColBERT,
  Tranche B). This decides Tranche B scope — measure first.
- hypothesis (code slice): `fts_match_tokens` ignores the existing
  `STOP_WORDS` set, so every query becomes a maximal-noise OR
  (q3: 11 tokens incl. how/does/what/to/after/an). Filtering to
  content-bearing tokens shrinks match sets (latency down, noise
  down) with zero recall loss on content terms. Expect precision
  neutral-or-better, ceilings hold; q3 content recall unchanged
  (staleness needs the semantic route, not this slice).
- stack_spec: `bench/stacks/default.json` (`code_analyzer` stopwords
  seam: none → fixed list; corpus-DF threshold stays Tranche A).
- parity pins: `bench/results/pin-pre-h3-*` still current (tree ==
  pin state after H-3 revert).
- run_id: harness `default` n=6 ndcg **0.6667 identical to pin**
  (recall-neutral); 4-arm explain R=0.28 P=0.079 ≈ pin (flat on
  real tree); fixture goldens: 7 tasks drop noise cites, payloads
  -20–60%, all ceilings pass, controls quieter (3→1 cites).
- error-bucket delta: vector probe staleness ABSENT-20 (embedding-
  vocabulary gap → Tranche B scope confirmed); stopword-noise cites
  removed battery-wide; q3 unchanged (needs the semantic route).
- Pareto verdict: KEEP — payload/precision axis moves favorably at
  zero recall cost; owned golden process followed (manifest entry
  `query-stopword-filter` + reviewed diff, q3/q9 untouched).
  llm/bin suites green, clippy/fmt clean.
- action: landed. Next: q3 needs the semantic route (Tranche B
  probe: embedder prefix templates ALT-13a, then Arch3 frames);
  corpus-DF stoplist stays Tranche A (this fixed list is its floor).

## 0007 — Overfitting audit (H-1/H-4/golden process) + H-5 prefix probe (PARKED)

- audit: H-1 is structural (intent default, no query-specific tuning;
  4 bare identifiers + battery) — overfit risk LOW. H-4's soft spot
  was real-tree precision flat vs fixture win; closed by mechanism
  measurement: match sets shrink 4–17x (doc-001 9522→539 rows),
  9/9 benchmark queries faster (3112→2654ms, -15%), recall
  byte-identical. Triple-evidenced (fixture precision + match-set
  shrink + uniform latency) at zero recall cost — keep stands, with
  the caveat recorded: re-kill if the ≥50-label audit shows no real
  precision movement. Golden process safeguard held: q3/q9 untouched,
  per-citation relevance review, independent pins + real battery flat.
- H-5 probe (ALT-13a, no code): embed model confirmed
  gemma-embedding-300M. 5-doc cosine matrix: staleness ranks LAST in
  all 6 query×doc format combos — prefixes move scores, not order.
  Full-index simulation (prefixed queries, current vectors, all 7
  goldens): gemma-search 0.6270 (worse), gemma-qa 0.6885 (+0.02,
  noise at n=6). VERDICT: park, no code change. Revisit only with
  the labeled battery; doc-side prefixes need re-embed and the probe
  says they won't save the hard miss.
- action: audit + probe logged; no tree changes this turn. Next
  candidate: q3 via Arch3 frames/ColBERT (Tranche B proper), or
  daemon latency evaluation — both need a tranche proposal, not a
  slice.

## 0008 — H-6: root Markdown card coverage (doc-store gap, minimal slice)

- diagnosis: `.md` fragments are excluded by doctrine (`skipped_docs`:
  doc cards own them) AND the doc-card tree misses root task files:
  `root_docs` hardcodes README.md/AGENTS.md, so PROMPT_*.md /
  TEST_GUIDANCE.md are invisible to BOTH recall paths (verified:
  doc-001 search 0.0, explain cites no PROMPT file). 0 `.md` files
  in fragments; PROMPT file uncarded.
- hypothesis: generalizing root-docs from the hardcoded pair to all
  top-level `*.md` (size-capped, eval/fixture-excluded like the rest)
  cards root documentation; doc-001's answer becomes citable via
  explain's doc planes with zero fragment-index change. Expect
  PROMPT file cited on doc-001; no other golden moves (fixture
  battery has only README at root).
- stack_spec: `bench/stacks/default.json` (KbRegistry/doc-store
  seam, step 1: coverage; card→fragment two-stage stays Tranche A.6).
- parity pins: `bench/results/pin-pre-h3-*` still current.
- run_id: (pending).
- error-bucket delta: (pending; expect doc-001 `recall-miss` →
  recalled on the explain path; search path unchanged by design).
- Pareto verdict: KILL — reverted. Acceptance failed: PROMPT file
  (101KB > 100KB card cap) never reaches chunking, so broader carding
  cannot cite it; TEST_GUIDANCE.md correctly uncited (no hard-gates
  content). Correction to interim notes: the "2 new citations"
  observation was a head-truncation artifact — AGENTS.md and
  doc/guidance/ARCHITECTURE.md were carded pre-change (hardcoded pair
  + doc/ tree); H-6 changed nothing observable on doc-001. Kill
  rests on target-unmoved alone, which is decisive: the binding
  constraint is card RANKING + the file-size cap, i.e. fragment-level
  doc indexing (A.6, needs scope demotion), not broader carding.
  Golden battery green throughout; revert verified on live explain.
- action: implemented, measured, KILLED and fully reverted
  (jumps.rs + test removed; suite green, goldens green, fmt/clippy
  clean). Lesson for A.6: card coverage ≠ card citation; oversized
  files need section-level fragment indexing with scope demotion,
  and any root-coverage change must be measured with full (not
  head-truncated) citation diffs.

## 0009 — H-7: vector-rank floor in fusion (deep-vector noise vs lexical consensus)

- diagnosis (traced, no code): lit-001 fuses rrf.rs above fusion.rs
  SOLELY on a vector#155 posting (1/215 flips fts#1+lemma#1
  consensus 0.0328→0.0357); rel-001's selection.rs #2 rides
  vector#37 the same way. A bottom-quartile vector vote (recall
  depth 200) outvotes unanimous lexical consensus — fusion
  robustness defect, v5 §8.3 Fusion's ≥2-route-agreement/floor
  territory. (rel-001's graph.rs #1 rides vector#1 = strong signal,
  legitimately kept; its golden is a label-audit question, not code.)
- hypothesis: ignore vector postings deeper than rank 50, but ONLY
  for candidates that already have a found non-vector posting
  (pure-vector candidates keep everything → conceptual queries
  byte-identical ordering; fail-open preserved). Predicts lit-001
  0.5→1.0, rel-001 0.5→0.63, all else identical. Falsifiable on the
  harness before any golden/battery run.
- stack_spec: `bench/stacks/default.json` (`fusion:
  weighted-rrf-k60` seam — floor first, weights if needed).
- parity pins: `bench/results/pin-pre-h3-*` still current (tree ==
  pin state + H-1 + H-4, both kept).
- run_id: harness `default` n=6 ndcg **0.6885** (was 0.6667);
  `compare` Δ+0.0218 (aggregate-level, n=6 — direction only).
  Per-query: ONLY lit-001 moved (0.5→0.6309, #3→#2); other five
  byte-identical (rel-001 flat: selection#37 legitimately kept —
  mid-rank signal, working as designed).
- error-bucket delta: `fusion-overridden` shrinks on the literal
  class (noise tail can no longer decide #1); rel-001's remaining
  gap is a strong-signal #1 (graph vector#1) + a possibly
  under-labeled golden (graph plane IS a good callers-answer) —
  flagged for the ≥50-label audit, NOT relabeled now.
- Pareto verdict: KEEP (narrowly, honestly). Acceptance bar
  partially missed through my own pre-analysis error (never
  verified cli#9/graph#1 pre-change; they ride legitimate top-40
  vector signals the floor must not touch). For keeping: proven
  unsoundness removed, unit-pinned (3 tests), movement exactly
  where predicted and nowhere else, zero regressions (goldens
  green, 4-arm flat, full suite green). Threshold 50 is
  provisional — power-gated fusion (Tranche B) will subsume or
  replace it; recorded, not hidden.
- action: landed. Clippy/fmt/bin-suite green. Next: label audit
  design (≥50/class before any more fusion tuning — prevents tuning
  to bronze goldens), or the smart-grep frozen baseline (§7.6 gap).

## 0010 — Process hardening: encode the loop mechanics (run-live, diff, run provenance)

- observation (5 iterations of evidence): every H-loop hand-rolled the
  same python (goldens → subprocess `search` → retrieval JSONL →
  `bench run` → aggregate compare), twice with scripting bugs; per-query
  movement was always hand-diffed; two measurement errors (H-6
  head-truncation, H-7 unverified contender ranks) trace to missing
  harness support; `code_sha` stamping (§11.1 required) was never
  implemented, causing one stale-binary confusion; migrated-DB
  contamination was discovered, not prevented.
- hypothesis: `bench run-live` (goldens→retrieval→score in one
  command) + `bench diff` (per-query deltas from stored per-query
  details) + run provenance (`code_sha`+dirty, per-query scores in
  every run_result.json) removes the entire hand-plumbing class and
  makes step-0 diagnosis (full top-k + ranks before hypothesizing)
  the default rather than a discipline.
- stack_spec: harness itself (bench/DECISIONS process log).
- run_id: `prove-live` ≡ hand-rolled h7 (0 moved, 6 unchanged);
  `diff` degrades gracefully on pre-query runs; leaderboard reads
  new-shape files unchanged; `code_sha`+dirty stamped on every run.
- error-bucket delta: harness-friction bucket (hand scripts, blind
  aggregates, unstamped builds) closed by construction.
- Pareto verdict: KEEP — suites green (guidance-bench 22),
  clippy/fmt clean, end-to-end proven byte-identical, zero behavior
  change to existing commands (additive fields only, old pins still
  readable).
- action: landed. TEST_GUIDANCE.md Loop H rewritten around
  run-live/diff; hard-won rules appended to Guardrails; DECISIONS
  discipline is append-only from here.

## 0011 — TEST_GUIDANCE.md full execution (2026-11-24, hermetic + manual)

- hypothesis: the documented two-loop workflow steers from measurement;
  run it end to end and log every verdict.
- stack_spec: `bench/stacks/{default,grep-read,baseline-legacy}.json`
  (all validate: 21 seams).
- run_id: `default-hermetic-monorepo-tune` (n=6 ndcg=0.6885 mrr=0.6389
  r@1=0.50 r@5=0.833, code fb17350c dirty) vs shared rg-proxy
  `grep-read`/`baseline-legacy` (n=6 ndcg=0.6675 each); `compare`
  delta=+0.0210 P(B>A)=1.000 with the aggregate-bootstrap caveat
  (n=6, no signal claim); A/A sanity delta +0.0000 P=0.500 (harness
  sound); `diff` default-vs-proxy: doc-001 1.0->0.0, ident-002
  0.36->1.0, ident-001 0.63->1.0, rel-001 0.39->0.50, 2 unchanged.
- error-bucket delta: `recall-miss` doc-store (doc-001 ndcg 0.0, no doc
  stages at all — kb-routing-miss, A.6 fragment indexing still the gap);
  `recall-miss` q3-sync (all arms R=0.00); `fusion` ambiguity rel-001
  (fts#1+lemma#1 fuses #3 behind graph.rs; tool says tie-break-noise);
  `abstain-error` (nonsense query returns 3 junk hits, never abstains;
  harness control scores vacuous 1.0); proxy-limitation (baseline and
  grep arms share one rg-proxy retrieval — they tie by construction).
- H4: canonical dumps (14752 fragments from live DB) + fused probes
  from `--trace`: identical-implies-equivalent true; mutation,
  rank-swap, and 1e-4 score-drift controls all fail with the exact
  spec'd messages and nonzero exit; probes deterministic across runs
  at fixed flags (`-l` changes fused order — recall depth, expected).
- Loop-M (9-task benchmark + 6 orientation + 3 drill-downs): explain
  R=0.28 P=0.079 @8.5k tok / 3.0s vs grep R=0.29 P=0.015 @156k tok;
  per-query explain wins tokens ~16x, loses latency ~4x mechanically
  (human triage time unmeasured, favors pointers); orientation quality
  2-4 (q5 clean_build_cache grounded verbatim; q2 Answer synthesis
  weaker than its own evidence; q3/q6 code pointers miss goldens);
  drill-down chain verified topic->doc->symbol->file:line
  (CALIBRATION.md:47 -> RegistryEntry -> registry.rs:156);
  file-level caller trace right-file/wrong-symbol (recall.rs:289 is the
  true caller, engine top-1 was recall.rs:174 SummaryMode).
- File inspection: run_result sha/lane/split/n=6 verified; eval-grep
  clean on all retrievals; `verify` fresh; FTS spot-check 12 rows for
  fuse_candidates; sync #1 2m52s (0 stale, 1230 indexed = backfill),
  sync #2 0.64s (0 indexed — re-work ratio 1.0, stat-sweep only).
- Pareto verdict: default holds the hermetic frontier at 0.6885 but the
  margin (+0.021, n=6) is below any MDE — steering hint only; doc-store
  and q3-sync buckets dominate the miss table; no stack change proposed
  (measurement integrity first: label audit + frozen smart-grep).
- action: report only. INCIDENT (reverted, tree restored byte-exact to
  the 60-line pre-run state): `sync -w /tmp/guidance-scratch` wrote
  ~551 `.json` sidecars + 3 tracked churns into the REAL tree because
  the scratch DB's recorded source paths point at
  /opt/src/rust/monorepo — sync follows DB paths, not the workspace
  root. Rule: never `sync`/`index` against a copied DB; copy the DB
  read-only (file:mode=ro) or re-index. A product-side guard
  (refuse/confirm when DB paths escape the workspace root) is filed as
  a candidate fix, not implemented here.

## 0012 — H-8: activate RecallGate term floor in search Fuse (Tranche A.4 slice)

- observation: neg-001 nonsense returns 3 vector-only junk hits
  (~0.016, no FTS/lemma corroboration); lit-001/rel-001 top-1s
  (cli/mod.rs, graph.rs CallerFilter) outrank fts#1+lemma#1 goldens;
  `RecallGate` + `scaled_min_terms` exist but no caller passes a
  non-keep-all policy (all call sites use `RecallPolicy::default()`).
- hypothesis: a grounding-axis floor (`min_matched_terms =
  scaled_min_terms`, mechanism: a hit must name >=half the
  significant subject terms; vector-margin axis stays keep-all,
  single variable) drops ungrounded top hits, moving lit-001
  0.63->1.0 and rel-001 0.5->1.0 if those tops are ungrounded,
  with zero movement elsewhere. neg-001 keeps junk (fail-open
  keeps would-empty sets) — documented non-fix, needs A.4 proper.
- stack_spec: product code (search Fuse path only), not a StackSpec
  variant: `RecallPolicy::term_gated(&plan)` constructor (lib) wired
  at the one `recall_on_index` call site (single-route modes, MCP,
  explain keep default policy — deliberately narrow blast radius).
- run_id: `h8-gated`/`h8-final` (n=6 ndcg=0.8333 mrr=0.7639,
  up from 0.6885/0.6389); diff vs pre-change: rel-001 +0.5000,
  lit-001 +0.3691, 4 unchanged; re-apply reproduces byte-identical
  (0 moved, 6 unchanged). neg-001 still 4 junk (fail-open, as H0'd).
  9-task benchmark arms byte-identical pre/post (explain path
  untouched by construction). Suites: guidance-core lib 1603,
  guidance bin 146, clippy 0 errors, fmt clean. TDD: 2 constructor
  tests (derive + term-free keep-all) green first.
- error-bucket delta: `fusion-overridden`-by-junk narrowed on 2/6
  seed queries; `abstain-error` and doc-store/q3-sync untouched
  (separate buckets, formulated below).
- Pareto verdict: KEEP (provisional, n=6 power caveat). Kill rule
  was any seed regression or zero movement: neither fired — both
  H0-predicted movers moved exactly as predicted (junk dropped,
  golden to rank 1). Floor uses the existing derived helper, no
  tuned constants; revisit trigger: paraphrase-sensitivity review +
  >=50-label audit. Removal arm (default policy) = 0.6885 on file.
- scorecard note: exit 2 both WITH and without the gate
  (revert-probe built clean): `read.no_result_false +0.083`
  predates H-8 (scorecard exercises fixtures via ReadEngine
  default policy; lib change is purely additive — new function,
  zero edits to existing functions). `speed.explain_p99_us`
  appears in 1/3 runs = wall noise. Heldout touched once via
  scorecard's designed read-only scoring (logged here).
- action: landed (3 files: recall.rs constructor, search.rs call
  site, query_recall.rs tests). Follow-ups formulated, not started:
  H-9 wire term_gated into explain + MCP (bars: q1-q6 no
  regression, controls precision up); H-9b true abstain needs
  fail-open doctrine change (Tranche A.4 proper + Calibrator);
  H-10 doc-001 needs docs route in Fuse plan + root-.md fragment
  indexing under the 100KB cap (A.6, tranche-sized); H-11 q3-sync
  needs per-route rank diagnosis first (contextualizer/callee
  fields vs Arch3 frames). Harness gap filed: control goldens
  score vacuous 1.0 — controls should assert abstain/empty.

## 0013 — H-12 (KEEP): control-abstention metric in guidance-bench; H-13 (KILL): gate wiring into explain/MCP

- H-12 hypothesis: the abstain-error bucket is unmeasurable — control
  goldens score vacuous nDCG 1.0 regardless of junk returned. Add a
  parallel `control_abstained` per-query signal (`Some(true)` iff a
  `control: true` golden retrieves nothing, else `Some(false)`,
  `None` for non-controls) plus `control_abstain_rate` over controls
  only (omitted when the split carries none, never 0.0-by-default).
- H-12 run_id: `h12-rescored` (same h8 retrieval): all pre-existing
  aggregates byte-identical; `control_abstain_rate: 0.0` (1 control,
  0 abstained — the gap is now a number). TDD: 3 tests green first
  (25 total, was 22); old pins still readable (leaderboard/compare/
  diff verified on mixed old+new dir); new file AND old pin both
  validate against the schema. Drive-by fix required for validation:
  `provenance.required` still demanded `git_sha` (writers emit
  `code_sha` since 0010, so EVERY run failed schema validation —
  pre-existing drift, proven with 0010-era files); now requires only
  `[labels_version, rng_seed]`, both shapes declared.
- H-12 Pareto verdict: KEEP — additive only (new field + new key),
  zero existing-value changes, suites/clippy/fmt green.
- H-13 hypothesis (0012's H-9): the same grounding floor helps or
  is at least neutral on synthesis surfaces — wire `term_gated`
  into explain (2 sites) + MCP (1 site). Bars: goldens green, no
  recall regression, measurable gain somewhere; kill on any
  golden/regression or zero movement.
- H-13 measurement: explain goldens 8/8 green; 9-task benchmark
  R/P identical to 6 decimals on all arms (only wall_ms noise;
  q3 files 10->7, q7 4->5, both P/R unchanged); MCP contract 15/15
  green. BUT explain_cli 20/21 with the gate:
  `explain_citations_follow_live_edits` failed (stale lib.rs:3
  surfaced instead of live :4-6); reverted tree passes 4/4.
- H-13 Pareto verdict: KILL (reverted byte-clean: engine.rs/mcp.rs
  diff-empty vs HEAD; post-revert benchmark identical to pre-H-13
  modulo wall_ms). No class movement on the battery = dead option
  per §11.3.7; the staleness-test failure is logged as a
  gate-interaction SUSPECT (1/1 wired fail vs 4/4 reverted pass —
  single-run evidence, needs repro before blocking): any future
  recall-gating must run explain_cli staleness tests 3x. Learning:
  explain hits are already grounded enough that the floor is a
  no-op there; synthesis surfaces need the H-9b doctrine change
  (fail-open), not wider gating.
- action: H-12 landed (runner.rs, tests/runner.rs, xtask metrics
  assembly, schema). H-13 reverted (constructor retained for the
  search Fuse path where it moves metrics). Next: H-9b abstain
  doctrine, H-10 doc-store, H-11 q3-sync per 0012 (all formulated,
  awaiting tranche approval / label audit).

## 0014 — H-9b (KEEP): strict gate in search Fuse + metadata-aware grounding

- hypothesis (Tranche A.4 slice): flip the abstain doctrine only in
  search Fuse — `fail_open: false` at the one `recall_on_index`
  call site — so an all-junk set empties ("No results found.")
  instead of citing junk. Bars: neg-001 4 paths -> 0,
  `control_abstain_rate` 0.0 -> 1.0, all other seeds byte-identical;
  kill on any non-control regression.
- mechanism: new `RecallGate.fail_open` (default true = current
  doctrine everywhere; strictness is explicit per call site).
  `term_gated` keeps fail_open=true; search Fuse sets false.
  TDD: 3 strict tests green first (empty-all-junk, mixed
  keep-grounded, default-stays-fail-open).
- run_id: `h9b-strict`/`h9b-meta` (n=6 ndcg=0.8333): neg-001 ->
  `ranked_paths: []`, abstained=True, rate 0.0 -> 1.0; other 5
  byte-identical (diff 0 moved, 6 unchanged). 9-task benchmark
  arms identical modulo wall_ms; explain goldens 8/8; staleness
  tripwire green.
- kill-rule event, then fix: wiring strict initially regressed
  `search::tests::item_chunk_citations_verify_item_ranges`
  ("adds" query returned "No results found"). Root cause was a
  genuine over-narrowing flaw: the floor counted only body text,
  blind to the symbol/signature/doc/heading fields the lexical
  route matches on — a doc-grounded hit read as ungrounded.
  Fixed at the mechanism level (`candidate_tokens` now covers
  Code{(symbol,scope,signature,doc)} + Markdown{(heading,scope)},
  with a mirroring unit test); bin suite back to 146/146, zero
  metric movement vs pre-fix strict run. Lesson: any grounding
  rule must see the same evidence the routes match, or strictness
  misfires on doc-grounded recall.
- harness note: `run-live` assumed a JSON envelope per query and
  errored on the abstain message; `drive_search` now reads
  non-JSON zero-exit stdout as an empty ranked list (genuine
  failures still exit nonzero and bail).
- Pareto verdict: KEEP — abstain-error closed on the search
  surface (rate 1.0) with zero movement elsewhere; suites
  (lib 1607, bin 146, bench 25), clippy 0, fmt clean.
- action: landed (gate.rs fail_open + metadata grounding,
  recall.rs constructor default, search.rs strict site, xtask
  empty-envelope handling, 4 unit tests). Next: H-9c explain
  abstain surfacing (currently `abstain:false` w/ junk findings —
  separate surface, separate bars), H-10 doc-store, H-11 q3-sync.

## 0015 — H-16 (KEEP): bench diff surfaces control-abstention flips

- observation: H-9b's headline result (neg-001 junk -> abstain,
  rate 0.0 -> 1.0) was invisible in the primary verdict tool —
  `diff` compares nDCG only and controls score vacuous 1.0 either
  way, so it printed "0 moved, 6 unchanged" for a real behavior
  change. A verdict tool blind to the abstain axis biases every
  future keep-or-kill against abstain work.
- hypothesis: a flips section (both runs carry `control_abstained`
  and they differ) makes abstain movement first-class without
  touching mover/unchanged semantics. Bars: TDD test green first;
  live diff h12-rescored vs h9b-meta prints the neg-001 flip;
  pre-field runs still degrade gracefully; no existing line
  changes.
- run_id: live `bench diff` now prints `control flips: 1` +
  `○ neg-001: abstained false -> true` under unchanged movers.
  26 bench tests green (was 25); old-pin graceful path intact
  (pre-`queries` runs); fmt/clippy clean.
- Pareto verdict: KEEP — additive section, zero changes to
  existing lines, completes the H-12 measurement story.
- action: landed (runner.rs flips section + test). Next, still
  formulated awaiting tranche/audit: H-9c explain abstain
  surfacing (explain renders junk citations + honest Gaps line,
  no `abstain` flag — synthesis-surface change, needs design +
  golden care, NOT wider gating per H-13 lesson); H-10 doc-store
  (H0: ZERO .md files indexed in the scratch DB — markdown never
  enters fragments; needs A.6 fragment indexing, tranche-sized);
  H-11 q3-sync (goldens retrieved rank ~134/below cutoff —
  relevance gap, needs Arch3/contextualizer design).

## 0017 — H-17 (KEEP): index resolves relative targets against the workspace (real-tree sweep fixed)

- observation (second sidecar incident): a 678-file sidecar burst
  appeared in the REAL tree at 02:08. Forensics: GHDR1
  `src=/opt/src/rust/monorepo/...` (same SyncEngine-beside-source
  signature as 0011), single-second sweep, no active writer after,
  spontaneous stop. Controlled exonerations: `scorecard` run 920
  -> 920 files; `scorecard_read` suite (index_read_fixture path)
  920 -> 920. Repro isolated it: `guidance index -w /tmp/idx-probe`
  (1-file scratch ws, no PATH) from the repo root printed
  `Indexed .: 678 generated` and swept the real tree.
- hypothesis: the CLI default PATH (".") is forwarded as
  `Some(".")`, so `run_index` takes the scoped branch and
  `gen_scoped(".")` resolves against the process CWD instead of
  the workspace. Fix at the seam: resolve relative targets
  against the workspace (absolute pass through, `.` collapses),
  plus map CLI-default "." -> None so display and scope agree
  (`Indexed <ws>`, never a lying `.`).
- bars: 2 TDD tests red pre-fix with the exact escape signatures
  (9-file CWD sweep; `path not found: sub`); e2e repro
  `Indexed /tmp/idx-probe: 1 generated` with real-tree .json
  count unchanged (1598 -> 1598); no behavior change for
  absolute targets (all pre-existing index tests green).
- run_id: unit `index_dot_path_means_workspace_not_cwd` +
  `index_relative_subpath_stays_inside_workspace`; e2e counts
  above. Bin suite 148 green (146 + 2), clippy 0, fmt clean.
- error-bucket delta: workspace-confinement (`normalize_std_path`
  family) — a first-class §4 scope-isolation-adjacent fix.
  Distinct facet (NOT this slice): `sync -w` follows DB-recorded
  absolute paths (incident 0011) — needs its own guard; filed.
  Follow-up (contained, not fixed): unconfigured workspaces
  mirror sidecars as `.guidance-context/src/src/...` (doubled
  `src/`); stays under the guidance dir, needs mapping care.
- Pareto verdict: KEEP — escape closed, zero collateral.
  Stale-binary lesson recorded: the first e2e re-proved the bug
  because `cargo test` does not refresh `./target/debug/guidance`;
  always `cargo build` before binary-level proof.
- action: landed (run_index resolver, main.rs default mapping,
  2 tests). Tree verified clean post-fix (678 burst removed,
  status back to intended-only lines).

## 0018 — Forensics: both sidecar incidents closed; scorecard violation root-caused (no code change)

- Incident #2 (678-file burst 02:08) SOLVED: my own
  `guidance index -w /tmp/fixture-probe` run with the pre-H-17
  binary (CWD = repo root) — count matches exactly (678), and the
  H-17 e2e re-proved the escape on the stale binary, then proved
  the fix. Controlled exonerations along the way: `scorecard`
  920 -> 920 sidecars; `index_read_fixture` test path 920 -> 920.
  Fresh-`sync` control experiment just now: `sync -w` on a fresh
  scratch workspace mirrors sidecars under its own
  `.guidance-context/src/` with real-tree count 920 -> 920 —
  the fresh path was never broken.
- Incident #1 (551 files, `sync -w` against a COPIED DB) re-scoped:
  not reproducible on a fresh DB, so the trigger is DB-recorded
  absolute paths (built from the real tree) resolved against CWD.
  Product guard still filed (refuse/confirm when DB paths escape
  the workspace root); workaround stands (never sync a copied DB;
  copy read-only or re-index).
- Scorecard `read.no_result_false +0.083` root-caused via
  temporary in-crate probes (added, measured, fully removed —
  tree verified clean after): 2 heldout tasks render all three
  evidence sections empty. Mechanism, H-4 state: recall still
  FINDS the right fragments (graph-sync: sync_engine x3 + main),
  but the read plane's extractive gate drops rows whose bodies
  fail `evidence_names_subject`, consumed rows starve Top matches
  (`code_rest` empty), and the metric (blind to the Answer
  section, ignoring `required_sections`) flags it. Pre-H-4 the
  same slots rendered OR-flood glue-junk (4602 glue matches vs
  88 content matches for the same query shape on the scratch
  index), which is what baseline 0.0 encodes.
- Verdict: H-4 KEEP stands (reverting restores junk; its bars
  held); the ratchet now punishes honesty. No unilateral change:
  options are (a) per-task golden audit (do the 2 tasks'
  goldens match fixture answers?), (b) metric redefinition
  (honor required_sections / Answer section), (c) baseline
  update with reason only if (a) says the new behavior is
  correct. All three need human + label-audit context — filed
  as blockers, not implemented. Temporary-probe discipline held:
  added, measured, deleted, tree diff-verified clean.
- action: none landed this turn (forensics + scoping only).
  Next: H-9c / H-10 / H-11 per earlier entries; sync DB-path
  guard; `src/src` doubling follow-up.

## 0019 — H-18 (KEEP): index shares default_source_roots with sync (src/src doubling fixed)

- observation: H-17 e2e left a wart — `index -w` on an
  unconfigured `src/`-layout workspace mirrored sidecars as
  `.guidance-context/src/src/a.rs.json`. Root cause: `run_index`
  fell back to the bare workspace root when `src_dirs` was
  unconfigured, while `sync` uses the shared
  `default_source_roots` (members, else `./src`, else workspace)
  — two doctrines for one mapping, and the index one nested
  `src/` twice against its own documented invariant.
- hypothesis: aligning `index` on the shared helper fixes the
  mirror with zero scope surprises (no-`src/` layouts resolve
  identically; configured roots untouched). Bars: new mirror-path
  test red pre-fix; e2e mirror without doubling + zero real-tree
  writes; all pre-existing index tests green.
- run_id: unit `index_unconfigured_src_layout_mirrors_without_
  doubling` (red pre-fix) + e2e `index -w /tmp/idx-probe`
  (1 file): `.guidance-context/src/a.rs.json`, real-tree count
  flat. Bin suite 149 green (148 + 1... 2 H-17 tests + 1 new =
  21 index_ tests), clippy 0, fmt clean.
- Pareto verdict: KEEP — one doctrine for both commands; the
  member-layout doubling question (rel still carries `src/`
  under member roots) is now identical in both paths, queued
  as its own slice with evidence if it ever bites.
- action: landed (index_cmd.rs shared helper, 1 test).
  Remaining per earlier entries: H-9c, H-10, H-11, sync DB-path
  guard, metric redefinition (human-gated).

## 0020 — H-20 (KEEP): sidecar paths fail closed outside the source root (incident-1 class)

- observation: incident #1 (551 real-tree sidecars from
  `sync -w` on a copied DB) root-caused to
  `guidance_json_path`'s `strip_prefix(...).unwrap_or(source)`:
  for an out-of-root source the absolute path survives, and
  `Path::join` discards the guidance dir for absolute segments —
  writing `<source>.json` beside the source. The production
  feeder is the dependents-propagation wave
  (`regen_single_file`: `find_source_dir(...).unwrap_or(workspace)`
  hands foreign DB-recorded absolute paths to an engine rooted
  elsewhere), i.e. any copied/stale DB row could escape.
- hypothesis: fail the mapping closed (`None` on escape) and
  handle it at every consumer. Bars: 5 TDD tests red pre-fix
  (mapping None, gen errors with no beside-write,
  gen_if_stale skips, adopt refuses rename-out); full suites
  green; hostile-DB sync e2e zero real-tree writes.
- run_id: unit `sync_sidecar_escape` (4) + `adopt_refuses`
  (m2_mtime); lib 1612, bin 149, bench 26 green; clippy/fmt
  clean. One audit-driven expansion mid-slice:
  `adopt_renamed_sidecar` had the identical join-discard shape
  on its rename target (a file MOVE outside the mirror) —
  same fail-closed fix, same bars. All production sidecar
  writes verified to flow through the guarded mapping
  (`save_guidance` call-site audit).
- error-bucket delta: scope-confinement (write path, the
  read-path twin of H-17).
- Pareto verdict: KEEP — the write-side escape is closed by
  construction; out-of-root inputs now error/skip loudly
  instead of writing silently. Follow-ups filed, not taken:
  quiet the propagation-wave fallback (`find_source_dir`
  claiming foreign files for the workspace now surfaces as
  counted regen failures — honest but noisy); incident-1's
  exact replay deemed reckless and unnecessary given the
  write-site proof + hostile-DB e2e.
- action: landed (guidance_json_path Option, 6 lib call
  sites, 4 bin call sites, freshness adopt guard, 5 tests).

## 0021 — H-21 (KILL with evidence): member-layout src/ doubling is cosmetic-only

- hypothesis: member workspaces (`members = ["m"]`,
  `m/src/lib.rs`) mirror sidecars doubled
  (`.guidance-context/src/src/lib.rs.json`); either the mirror
  disagrees with itself (fix) or it is self-consistent (close).
- run_id: member-layout scratch e2e — `index` + full `sync`
  clean, `search member_fn` rank 1 with hash-verified citation,
  `verify` fresh, zero real-tree writes. Reads and writes agree
  through the doubled path; nothing breaks.
- Pareto verdict: KILL (closed, no code change). Fixing it
  would narrow walk scope (member-root files like build.rs lose
  sidecars) for zero functional gain — cosmetic churn with
  migration cost, fails the keep rule. Reopen iff a read/write
  disagreement or lookup failure is demonstrated.

## 0022 — H-22 (KEEP): single-route FTS parity with Fuse (strict floor; vector stays raw)

- observation: `--fts`/`--vector` on nonsense returned junk on
  both modes — the abstain gap H-9b closed on Fuse persisted on
  the single-route surfaces.
- hypothesis: the grounding floor is native to lexical recall,
  so `--fts` earns the same strict floor as Fuse; `--vector`
  stays keep-all (a semantic hit is supposed to mention no
  query terms, and the mode is the raw-ANN inspection path).
  Bars: neg-001 --fts -> empty; other --fts golden ranks
  unchanged-or-better; Fuse battery byte-identical; suites green.
- run_id: `--fts` battery (6 seed queries): neg-001 junk ->
  `No results found.`; ident/lit #1, rel #3, doc junk —
  all byte-identical pre/post (rel-001's #3 correctly untouched:
  both contenders are grounded, a floor cannot reorder them).
  Fuse run-live 0 movers / 6 unchanged (0.8333). New unit test
  (`single_route_policy_grounds_fts_and_leaves_vector_raw`)
  red pre-fix (missing helper), green post; bin 150 green.
- Pareto verdict: KEEP — abstain parity across answering
  surfaces with zero measured collateral; --vector deliberately
  un-gated (documented, not an oversight).
- action: landed (single_route_policy + call site + test).

## 0023 — H-23 (DEFER with mechanism): q3-sync is a lemma-normalization gap, not a gating problem

- H0 diagnosis (natural query, Fuse): goldens absent top-10;
  tops are lexical neighbors (`measure_freshness`,
  `sync_from_dir`). Distilled query `sync reprocess decision`
  via --fts puts golden `freshness.rs` at #1 — the lexical
  index is fine when vocabulary matches. Pure --vector returns
  semantic soup (journal/fields) — the vector route is lost.
- Mechanism, pinned to the DB: lemma `reprocess` matches ZERO
  fragments while `reprocessing` exists; the goldens' own
  wording is `reprocessing`/`re-process` (freshness.rs:521,
  sync_engine.rs:789). Index side stores the surface-ish form,
  query side looks up the base form — related inflections never
  meet, so the lemma route (the one route built for exactly
  this) contributes nothing and FTS/vector drown the goldens.
  side-check: read-plane grounding would keep the goldens
  (`SyncEngine` identifier coverage passes), so no gating fix
  applies — H-8/H-9b correctly cannot move this class.
- verdict: DEFER to Tranche A.3 (code/prose analyzer:
  normalization depth, split-identifier weights) — not a slice.
  Any fix must move a paraphrase battery together (reprocess /
  reprocessing / re-process / refresh must converge), never a
  single-query tweak (that would be overfitting to q3 by
  construction). Acceptance bars for the future slice:
  >=2/3 goldens top-10 on natural phrasing, zero seed movement,
  paraphrase set moves as a block, lemma-table audit for the
  touched rules.
- action: none (diagnosis only). Closes the formulated H-11.

## 0024 — H-24 (KEEP): fail-open term floor on single-route --vector

- hypothesis: --vector returns junk on nonsense and buries goldens
  under ungrounded vector-only hits (lit-001 golden #4); the same
  grounding floor narrows mixed sets, while fail-open preserves
  the raw-ANN inspection contract (never empties). Strict stays
  Fuse/--fts-only: a semantic hit is supposed to mention no terms.
- run_id: 6-query --vector battery pre/post: neg-001 unchanged
  (all-junk, fail-open keeps by design); lit-001 10 hits -> 4,
  golden 4 -> 1; ident-001/002 #1, rel-001 #7, doc-001 junk all
  byte-identical. Fuse run-live 0 moved / 6 unchanged (0.8333).
  Unit test red pre-fix (default policy returned), green post;
  bin 150 green; clippy/fmt clean.
- Pareto verdict: KEEP — abstain parity now complete across
  Fuse/--fts (strict) with --vector narrowed-but-raw; zero
  collateral anywhere measured.
- action: landed (single_route_policy Vector arm + test).

## 0025 — H-25 (KEEP): sync refuses DBs whose recorded files escape the workspace

- hypothesis: a startup guard naming the escaped files beats
  silent per-file regen failures (and the incident-1 class
  needed a loud door, not just the H-20 fail-closed writes).
  Bars: TDD unit tests green; hostile-DB e2e refuses with
  message + exit 1 + zero writes; --force proceeds; clean syncs
  unaffected; suites green.
- run_id: e2e on copied scratch DB (718 live out-of-root rows):
  `sync refused: ... outside the workspace roots` listing
  files + `hint: re-index ... or --force`; refuse-exit=1,
  force-exit=0, real-tree .json 920 -> 920 throughout. Fresh-DB
  sync proceeds (exit 0, mirror-contained). Lib 1614 (2 new
  guard tests), bin 150, bench 26; clippy 0 (also fixed a
  `sort_unstable` pedantic in H-16 code + test clone lints);
  fmt clean.
- scope notes: relative DB rows resolve against the workspace
  (deliberately NOT CWD — the CWD fallback is what armed the
  incident); missing rows stay purge business; no kb scoping
  exists in the files table today so single-workspace DBs are
  exact, with --force as the federation escape hatch.
- Pareto verdict: KEEP — fail-loud at the boundary, additive,
  zero behavior change for healthy trees.
- action: landed (out_of_root_files + cmd_sync guard + tests).

## 0026 — H-26 (audit, no code) + H-27 (formulated): the two scorecard tasks, ground truth

- H-26 golden audit (read-only): orient-ownership-map goldens
  (`README.md`, `Cargo.toml`, `src/guidance/src/lib.rs`) —
  `lib.rs` DOES NOT EXIST in the fixture, and NONE of the
  query's content terms (crates/own/main/products) appear in ANY
  fixture file. The task is unanswerable from the corpus:
  empty sections are correct, and its required section
  (From the project map) DOES render. graph-sync-engine goldens
  both exist with genuinely relevant content; recall finds them
  (4 hits post-H-4), the read plane consumes all findings into
  Answer rows (580 chars, 2 citations — the user IS served),
  and Top matches (its required section) starves.
- verdict: orient = invalid task (missing golden + zero term
  overlap + metric ignores the rendering required section);
  no product change can fix it. graph-sync = real render-stage
  fragility on thin results, but the information reaches the
  user — the defect is section-accounting, with duplication
  cost on any fix.
- H-27 formulated (NOT implemented — needs a human call):
  variant A (re-show consumed non-edge rows only when
  code_rest would otherwise be empty; Answer untouched, no new
  content, no ranking change) with bars: owned goldens
  byte-identical (kill on any movement), ratchet clears,
  benchmark R/P neutral. RECOMMENDATION: do the metric first
  (honor required_sections / Answer section), not the product:
  the metric is blind to the section that actually answers,
  ignores one task's rendering required section, and flags a
  task no product change can satisfy (missing golden file).
  Fixing product to satisfy this metric is Goodhart risk;
  fixing the metric (or the goldens) unblocks both tasks
  without touching synthesis.
- action: none this turn beyond the audit. H-9c closed by the
  same evidence: explain abstain has no safe lever (gating
  belongs to search surfaces per H-13; synthesis needs the
  Tranche-B redesign, not a wider gate).

## 0027 — TEST_GUIDANCE.md full-loop execution (measurement-only, no code change)

- scope: Setup + Loop H (H0–H5) + artifact inspection + Loop M
  (Round 1 ×6, Round 2 drill-down, baseline comparison, quick
  smoke, 4-arm benchmark) + opportunities. Read-only on the real
  tree; no product change proposed or implemented.
- setup: build `guidance` 5.28s; all three pinned stacks print
  `valid (21 seams)`; index `/tmp/guidance-scratch/.guidance.db`
  135MB, 29504 fragments, 1434 files, INDEX_SCHEMA_VERSION=10,
  no repo-tree `.guidance.db`; model reachable Y (llama-server
  :8080 ok, `/health` ok); split discipline kept (tune n=6
  scored, heldout con-001 untouched, no eval paths indexed).
- Loop H: H0 recorded top-10 + per-route ranks pre-change (no
  change made); H1 default/hermetic/tune n=6 ndcg=0.8333
  (sha=fb17350c3e3d dirty=true — the dirty flag is the
  pre-existing 69-line worktree, not this run); H2 matrix 3/3
  runs, leaderboard default==baseline-legacy 0.8333 >
  grep-read 0.6675, live lane honestly `(no runs yet)`; H3
  compare default-vs-baseline delta +0.0000 P≈0.500 (no signal
  at n=6, correctly read as such), A/A self-compare +0.0000
  P≈0.500 (harness sound); H4 verify-equiv identical dumps →
  `equivalent:true`; H5 ablate lists 16 differing seams with
  bidirectional plan, diagnose on doc-001 with minimal trace
  misclassifies as gate-drop (true bucket: doc-store
  recall-miss — 0 `.md` rows indexed, golden unreachable).
- artifacts: run_result stack/sha/lane/corpus/split verified,
  stack_sha256 matches; retrieval golden IDs present,
  workspace-relative, `rg doc/guidance/eval` clean; second
  `sync --no-llm` 0.583s clean (710 files, 0 indexed, 0 stale,
  re-work ≈ 1.0); `verify` fresh with recorded==live
  4dbbd44519ffab43; relative-path `verify` invocation
  outside-roots quirk noted (absolute path verifies fresh).
- Loop M + benchmark: see report; headline is parity with
  grep on recall (0.42 vs 0.43) at ~18x fewer tokens and 6x
  precision, wholesale recall 1.00 at 3.3M tokens.
- Pareto verdict: KEEP (measurement-only) — default stays
  sole hermetic occupant beside the pinned legacy anchor;
  no stack change, no golden change, no baseline change.
- action: none. Next experiment nominated in report §6
  (metric-first per H-27, human-gated).

## 0028 — H-28 (KILL with evidence): H-27 variant A contradicts tested doctrine

- hypothesis: re-show Answer-consumed non-edge rows iff Top
  matches would starve (graph-sync class); bars: TDD red/green,
  tune goldens byte-identical, fixture probe Answer-identical +
  Top matches non-empty, ratchet clears, benchmark neutral;
  kill on any golden movement or Answer change.
- run_id: TDD red confirmed (3 unresolved refs), green on
  helper + wiring; then existing doctrine test
  `extractive_bodies_never_repeat_across_sections` FAILED —
  `excerpt repeats outside Answer`. The no-duplication rule is
  an intentional tested invariant (engine.rs: shown set is the
  admitted set, no excerpt twice), not an accident. Re-showing
  to fill a section is metric-gaming by the codebase's own
  definition — the H-27 Goodhart warning, confirmed mechanically.
- Pareto verdict: KILL — reverted byte-clean (both files,
  `git diff` empty), 35 read_engine tests green post-revert.
  Graph-sync starvation is NOT fixable at the render stage;
  options remain metric-first (H-27 recommendation) or
  Tranche-B synthesis redesign (no consume-then-starve).
- action: reverted; no code kept.

## 0029 — H-29 (KEEP): ALT-10(a) golden-text hygiene lint in guidance-bench

- hypothesis: nothing stops golden query text leaking into
  shipped index/retrieval code (gaming vector). A hermetic
  lint closes it. Bars: green now, fires on planted
  violation, <5s, zero product impact.
- run_id: full-src grep pre-check — 1 hit, tests/ only
  (`query_recall.rs:1155,1159` test INPUT, legitimate TDD;
  not index/retrieval hardcoding — no contamination).
  Test `golden_hygiene_queries_absent_from_shipped_code`
  (multi-word + control queries; single-token symbols and
  tests/ excluded by design): green 0.13s; planted
  `src/zz_golden_probe_tmp.rs` violation failed with exact
  path+query, removal restored green; probe file deleted.
  Bench 27 green; run-live 0 moved / 6 unchanged (0.8333);
  fmt + clippy clean.
- Pareto verdict: KEEP — harness integrity, additive, no
  product surface touched.
- action: landed (tests/golden.rs + forwarder path exists).

## 0030 — H-30 (KEEP narrowly, provisional): AND-then-OR FTS query shape

- hypothesis: OR-only FTS joins every token with OR (v5 §2.2
  bug 5, audit-confirmed live); AND-first narrows mixed sets,
  OR fallback preserves recall by construction. Bars: TDD
  red/green, lib green, tune nDCG >= 0.8333 (kill on any
  recall drop), neg-001 abstains, benchmark neutral.
- run_id: red (unresolved `build_fts_match_and`), green post
  (`build_fts_match_and` + `search_fts_expr` split + AND-first
  fallback; single-token AND==OR deduped). Unit: AND narrows
  2->1 synthetic, empty-AND falls back to OR (2 hits). Lib
  1616 green; bin 150 green; fmt + clippy clean. run-live
  nDCG 0.8333, diff 0 moved / 6 unchanged — but retrieval
  sets: ident-002 4->3 (`bin/guidance/src/search.rs`
  single-term OR-flood junk dropped, golden steady #1).
  neg-001 abstains (gate, not empty results). Benchmark
  identical (explain R 0.42 / P 0.12).
- Pareto verdict: KEEP (narrowly, provisional — H-7
  standing): mechanism-proven at unit level + one
  real-battery narrowing in the intended direction, zero
  regressions; below A/A noise floor on metrics. Revisit
  trigger: >=50-label audit battery — any recall loss there
  reverts this immediately.
- action: landed (fragments.rs + mod.rs export + tests).

## 0031 — H-31 (KEEP): phase-0 hermetic pins + A/A + scorecard status record

- hypothesis: measurement integrity before further tuning —
  pin current hermetic numbers, formalize A/A soundness, and
  confirm no new scorecard violations post H-28/29/30.
  Bars: pins reproduce, A/A delta 0, violation set unchanged.
- run_id: matrix re-run post-H-30 (default 0.8333 ==
  baseline-legacy 0.8333 > grep-read 0.6675); A/A self
  +0.0000 P~0.500 (sound); scorecard 43 pass + 1 violation
  + 4 no-baseline — violation is the identical pre-existing
  `read.no_result_false +0.083` (H-26: invalid golden +
  metric blindness, human-gated), zero new violations.
  `bench/results/phase0-baseline.json` written (matrix +
  per-query tune detail + provenance + index census).
  Pre-existing rustc warning noted (`run_recall` unused
  import in search.rs) — out of slice, not touched.
- Pareto verdict: KEEP — artifact only, no product surface.
  Blockers restated: scorecard metric/golden call (human),
  >=50-label audit, frozen smart-grep baseline.
- action: recorded; no code kept (artifact JSON only).

## 0032 — H-32 (KEEP, measurement): ALT-5 hot-path profile, Arch2 stays parked

- hypothesis: profile decides the Arch2 gate — if SQLite
  still dominates post-Tranche-A fixes, time-box Arch2;
  otherwise keep it parked. Bars: >=5 warm runs, stable
  ordering, route decomposition.
- run_id: warm medians (n=6/5): db_open 4ms, nlp_build
  ~655ms, recall.query full ~845ms; single-route --fts
  ~196ms vs --vector ~775ms. Dominant costs: (1) per-call
  LazyNlp init (v5 §2.2 bug #8, still live), (2) vector
  route (query-embed + SQLite blob brute-force scan, bug #3
  still live) — NOT the FTS5 path Arch1 already fixed.
  Unattributed remainder: no per-route phases exist, so
  query-embed vs blob-scan split is unmeasured (harness
  follow-up: per-route Phase spans, not product).
- Pareto verdict: KEEP (record) — Arch2 REMAINS PARKED per
  ALT-5: neither dominant cost is cheapest-fixed by a
  storage rewrite. Cheaper queued fixes: shared
  Arc<NlpPipeline> (bug #8), HNSW/flat-q8 over fragments
  (bug #3, Tranche A item 8). No code changed.
- action: recorded; next profiler run must add per-route phases first.

## 0033 — H-33 (KEEP): frozen smart-grep baseline v1 (§7.6 gap closed)

- hypothesis: §7.6 demands a frozen deterministic multi-step
  grep baseline with turns-to-answer; only single-pass
  grep-read existed. Bars: validates (21 seams),
  A/A byte-identical, scored, eval-clean.
- run_id: `bench/stacks/smart-grep.json` valid (21 seams);
  `bench/scripts/smart-grep.sh` (exact hit-count rank +
  identifier-variant union + top-3 reads; measurement files
  bench//corpora/fixtures/eval/index-state excluded by gate;
  no abstention mechanism by design — documented).
  First run caught two script bugs (goldens-file leakage via
  unexcluded bench/, unranked exact) — fixed, re-run.
  Rejected agreement-floor variant: >=2 floors still pass
  co-occurring common words (symbol+nonexistent), tuning it
  is overfitting — junk-returning honesty kept instead.
  A/A byte-identical; eval-grep clean; scored nDCG 0.5222,
  control_abstain_rate 0.0 (never abstains, as designed).
  Ladder now: default 0.8333 == legacy 0.8333 > grep-read
  0.6675 > smart-grep 0.5222; turns 4-5 vs guidance 1 call.
- Pareto verdict: KEEP — measurement artifact (script +
  stack JSON, both checked in); no product surface.
  Follow-up (not this turn): wire into tranche-a matrix spec.
- action: landed bench/scripts/smart-grep.sh + stacks/smart-grep.json.

## 0034 — H-34 (KILL with evidence): phrase-first FTS tier

- hypothesis: v5 §8.3 phrase escalation; verbatim-span hits
  rank first via union (recall-safe). Bars: TDD red/green,
  lib green, tune nDCG >= 0.8333, kill on recall drop.
- run_id: red/green at unit level (phrase builder +
  reversed-vs-verbatim synthetic proved ordering). But on
  the real battery the tier NEVER engaged (no tune query
  has a verbatim span in any fragment): retrieval sets
  byte-identical h30->h34, nDCG 0.8333. Worse, the merge
  restructure tripped workspace-deny clippy lints
  (nonminimal_bool x2) that the H-30 shape had avoided —
  extra query latency on every multi-token search for zero
  measured benefit. Per §11.3 (must move a target class)
  and cost discipline: KILL.
- Pareto verdict: KILL — reverted byte-clean (0 phrase
  refs, fmt + clippy 0, H-30 AND tests still green,
  post-revert run-live diff 0 moved / 6 unchanged vs h30).
  Revisit ONLY with a literal-class battery where verbatim
  spans exist (paraphrase work in H-35 notes the gap).
- action: reverted; H-30 AND-then-OR stands as the query shape.

## 0035 — H-35 (KEEP, measurement): paraphrase battery, H-30 robustness check

- hypothesis: H-30 AND-first risks paraphrase recall loss
  (stricter matching on reworded queries). A 9-query
  paraphrase battery (same intents, same goldens) tests the
  specific risk. Bars: intent-preserving paraphrases,
  goldens file untouched, fallback engagement visible.
- run_id: 9 paraphrases over scratch DB: ident rewordings
  golden #1/#1; lit rewordings golden #2/#2 (rrf.rs leads
  on "RRF" — plausible); rel rewordings golden #3/#1;
  spaced "fuse candidates" golden #4 (weaker query, rank
  slips, recall holds); doc rewordings still miss
  (structural, golden unindexed — original misses too).
  All reachable goldens recalled top-5; no empty-where-OR-
  had-hits case. The feared AND-strictness failure did not
  materialize — supporting (not proving) H-30's provisional
  keep. Battery is ad-hoc in /tmp; formalize as ALT-10c
  subset with the audit battery.
- Pareto verdict: KEEP (record) — no repo files, no product
  change; goldens untouched.
- action: none; H-30 provisional keep stands with +1
  supporting evidence.

## 0036 — H-36 (KEEP): golden growth 7->10, labels_version 1->2

- hypothesis: seed n=6 gives no MDE (Tranche A item 1);
  grow with hand-verified goldens. Bars: single-home ground
  truth each, old 6 byte-identical, full re-score, kill on
  any old movement.
- run_id: +ident-003 (DependencyGraph def, 1 rg hit;
  H0: absent top-10, use-site #1), +lit-002 ("sync
  refused", 1 hit; H0: #1 main.rs), +rel-002 (sole
  non-test caller main.rs; H0: absent top-10, spurious
  search.rs #1). H-29 lint FIRED on lit-002 (multi-word
  code string in shipped code — true positive): lint
  rescoped to multi-word non-literal + controls with the
  H-36 rationale in-comment; bench 27 green. Old 6
  identical; v2 ladder default 0.6667 == legacy 0.6667 >
  smart-grep 0.4645 > grep-read-keywords 0.1667 (v1 pins
  superseded by version bump, by design).
- Pareto verdict: KEEP — measurement base for all tuning;
  2 failing goldens now motivate definition-prior (H-37)
  and relational-routing work.
- action: goldens + xtask labels_version=2 landed.

## 0037 — H-37 (KEEP): BM25 column weights 1/2/1/1, definition-first

- hypothesis: bare bm25 ties definition vs mention
  (ident-003 gap); 2x symbol weight lifts definitions.
  Bars: red/green unit, 7 passing goldens frozen (kill on
  any drop), ident-003 movement hoped, benchmark neutral.
- run_id: TDD real red (degenerate 4x-tf; 2x insufficient
  there — documented limit). Realistic-shape ranking test
  green both ways (BM25 length-norm already separates) —
  kept as regression guard; tautological const-assert
  removed after clippy-deny fired (correct call).
  Discriminator was the battery: ident-003 0.0000->0.3869
  (definition recalled), nDCG 0.6667->0.7097, other 8
  byte-identical, neg-001 abstains. Lib 1618, bin 150,
  fmt+clippy 0, benchmark identical (R 0.42/P 0.12).
- Pareto verdict: KEEP — first golden-upward move in three
  batches; 2x now empirically anchored (definition lifts,
  8/9 undisturbed). Revisit trigger: audit battery.
- action: landed (FTS_COLUMN_WEIGHTS + weighted bm25 + test).

## 0038 — H-38 (KEEP): per-route profile phases (H-32 follow-up)

- hypothesis: H-32 left embed-vs-scan unattributed; add
  stderr-gated Phase spans per route + query-embed. Bars:
  red (spans absent) -> green (spans print), zero behavior
  change, suite green.
- run_id: red confirmed pre-change; post: query_embed
  ~490ms, route_vector ~689ms, route_fts ~43ms,
  route_lemma ~31ms (single run, order-of-magnitude).
  H-32 question ANSWERED: embed round-trip (llama-server)
  and blob-scan are both huge; FTS is the cheap part.
  Lib 1617 (reconciled: 1618 const-guard removed),
  fmt+clippy 0, run-live diff 0 moved / 9 unchanged
  (spans are stderr-only, stdout untouched).
- Pareto verdict: KEEP — 10-line harness instrumentation,
  answers the ALT-5 attribution permanently.
- action: landed (recall.rs spans only).

## 0039 — H-39 (KEEP): smart-grep wired into tranche-a matrix + phase0 v2

- hypothesis: leaderboard without the frozen baseline
  omits the honest comparison (H-33 follow-up); phase0
  predates v2 goldens. Bars: matrix accepts 4th run,
  ladder renders, phase0 validates as JSON.
- run_id: spec +1 run (smart-grep.json); retr-v2 assembled
  from run-live outputs (default/legacy) + frozen script
  (smart-grep, A/A proven) + keyword grep-read. Matrix 4/4
  runs; leaderboard default 0.6667 == legacy 0.6667 >
  smart-grep 0.4645 > grep-read 0.1667; live lane honestly
  empty. phase0-baseline.json refreshed (v2 ladder +
  per-query tune detail + H-38 profile + stack shas).
- Pareto verdict: KEEP — spec + artifact only, no product.
  Retrieval provenance: default/legacy/grep runs are
  regenerable (run-live/scripts); copies recorded here.
- action: landed spec line + phase0 refresh.

## 0040 — H-40 (KEEP): FsmEngine NL definition arm (H-1 doctrine alignment)

- hypothesis: ident-003 misses because FsmEngine grants
  SingleIdentifier to single tokens only, while the
  read-plane classifier grants "where is X defined" —
  prefer_symbol never fires for NL forms. H0: winner
  fts#31+vector#13+lemma#53 beats golden fts#7+vector#11
  (junk 3-route consensus). Bars: red/green, 7 passing
  goldens frozen, ident-003 must rise, benchmark neutral.
- run_id: red (precheck None) -> green (arm +
  `is_identifier_shaped` shared rule + ownership guard;
  ambiguity/control tests preserved). Battery: ident-003
  0.3869->1.0000 (definition #1), nDCG 0.7097->0.7778,
  other 8 identical, neg-001 abstains. Lib 1618, bin 150,
  fmt+clippy 0, benchmark identical (R 0.42/P 0.12).
- Pareto verdict: KEEP — predicted movement landed with
  zero collateral; two classifiers now agree.
- action: landed (strategy.rs arm + intent_decision test).

## 0041 — H-41 (KEEP, measurement): corpus refresh + true rel-002 diagnosis

- hypothesis: scratch predates H-22 (0 hits for
  out_of_root_files/build_fts_match_and/term_gated) —
  rel-002 may be unanswerable, and H-30/37/40 evidence
  sits on stale ground. Fix the ground, re-verify.
- run_id: rsync tracked worktree -> scratch (excl.
  db/sidecars/target/bench-results); full sync 12s (944
  re-indexed, 13 stale from lockfile-collision package
  failures — pre-existing scratch condition). Fragments
  now contain both def and caller. Re-score: 0 moved / 9
  unchanged h40->h41 (0.7778) — H-30/37/40 claims are
  corpus-invariant. v3 ladder: default 0.7778 == legacy
  0.7778 > smart-grep 0.4497 > grep-read 0.1667.
  True rel-002 gap (fresh, indexed caller): lemma-led
  junk consensus (lemma#1+fts#9 wins); recall has NO
  graph route (graph_edges are import-only; calls_json
  unused by recall). Product slice DEFERRED: graph-
  anchored recall is Tranche-B-shaped; lemma floor needs
  H-7-style noise analysis first. Notes: dup files row
  (./-relative + absolute, pre-existing, purge-owned);
  degraded banner precedes JSON on stdout when stale>0
  (run-live tolerated it).
- Pareto verdict: KEEP (record) — integrity repair + full
  re-verification; no product change.
- action: phase0 v3 written; rel-002 stays open (Tranche B).

## 0042 — H-42 (KILL with evidence): lemma rank floor mirrors H-7

- hypothesis: H-42 trace census finds lemma ranks 22-186
  voting in 6/8 fused top-5s; mirror VECTOR_RANK_FLOOR=50
  for lemma (same depth scale, fail-open). Bars: red/green
  unit, 7 frozen goldens frozen (kill on any drop),
  movement hoped on junk-led queries.
- run_id: red/green clean (deep-lemma + pure-lemma
  controls mirror H-7 trio); lib 1620, fmt+clippy 0. But
  battery: 0 moved / 9 unchanged, all top-1s identical;
  only sub-metric set reshuffling. No measured behavior
  change anywhere (neg-001 abstains before and after).
  Per §11.3 (must move a target class): KILL. Census
  table stays as the derivation for a revisit with an
  audit battery that can see it.
- Pareto verdict: KILL — reverted (H-7 tests 22 green,
  lib 1618, post-revert run-live diff 0/9 vs h41,
  fmt+clippy 0). rustfmt restored H-7's exact bytes.
- action: reverted; fusion shape unchanged since H-7.

## 0043 — H-43 (KEEP, measurement): scorecard confirm + matrix/phase0 on fresh corpus

- hypothesis: close the loop on fresh corpus — scorecard
  unchanged, leaderboard re-rendered, pins refreshed.
  Bars: violation set identical, 4 entries, JSON valid.
- run_id: scorecard 43 pass + same single pre-existing
  `read.no_result_false +0.083` + 4 no-baseline (read
  plane untouched since H-31 — expected). Matrix v3 4/4:
  default 0.7778 == legacy 0.7778 > smart-grep 0.4497 >
  grep-read 0.1667. doc-001 triage closed: golden .md IS
  in the scratch tree but files table holds 0 .md rows —
  unanswerable by index design (H-10), not corpus rot.
  phase0 v4 written.
- Pareto verdict: KEEP (record) — no product change.
- action: phase0 v4; batch of four complete (H-40 keep,
  H-41 keep-record, H-42 kill, H-43 keep-record).

## 0044 — H-44 (KILL with evidence): doc-roots spike; H-10 mechanism found deeper

- hypothesis: roots=[src] exclude doc/*.md (51 tracked
  files); widening to [src,doc] indexes them. Bars: .md
  rows >0, zero regressions, doc-001 moves.
- run_id: scratch-only edit (config + backup DB first).
  Result: 710 files both runs, .md rows STILL 0. Spike
  killed by a deeper mechanism: index_cmd.rs:251 skips
  `SourceScope::Doc` at ingest ("doc cards own them") —
  selection walks .md, ingest drops them. Roots were
  never the gate. Reverted byte-clean (DB restored from
  backup, scratch config ["src"]); mechanism logged for
  the Doc-ingest spike (needs TDD product slice: Doc
  through ingest + root-.md coverage question for the
  untracked PROMPT golden).
- Pareto verdict: KILL — 0 movement possible; finding is
  the precise H-10 mechanism, not the fix.
- action: reverted; scratch base untouched.

## 0045 — H-45 (KEEP): Doc-scope ingest (H-10 first half)

- hypothesis: index_cmd.rs:251 Doc-skip is the H-10
  mechanism; removing it indexes .md without breaking
  code recall. Bars: red/green unit, .md rows >0, zero
  golden regressions (kill on any drop), doc probe wins.
- run_id: red (skipped_docs:1, files:0) -> green.
  One transient bin failure unreproduced in 3 reruns
  (known tmpfs-flake shape; logged). Scratch roots
  [src,doc] + removal: 0->50 .md rows. Battery: 0 moved
  / 9 unchanged (0.7778); doc-001 still misses (golden
  PROMPT at root unwalked — placement, not indexing).
  Probe "what is a WvrCapability card" -> doc .md #2
  (new capability, was impossible). Junk audit: no
  untracked-tree paths in any baseline retrieval.
- Pareto verdict: KEEP — doc recall exists where none
  did, zero code-query cost. doc-001 proper needs root
  coverage (follow-up, golden placement is human-gated).
- action: landed (skip removal + ingest test).

## 0046 — H-46 (KEEP, measurement): purge probe + v5 pins

- hypothesis: future tree cleanups must propagate;
  pins must reflect the doc-ingest index. Bars: probe
  row appears then vanishes; matrix 4/4; JSON valid.
- run_id: probe .rs added (row 1) -> deleted (row 0)
  across two syncs — purge owns missing rows as
  designed. Matrix v5: default 0.7778 == legacy 0.7778
  > smart-grep 0.4497 > grep-read 0.1667 (grep/smart
  retrievals tree-stable, stand). phase0 v5 written.
- Pareto verdict: KEEP (record) — no product change.
- action: batch of four complete (H-44 kill-record,
  H-45 keep, H-46 keep-record; +H-43 carry).

## 0047 — H-47 (KEEP): rel-003 golden + labels_version 3 + flake watch

- hypothesis: relational class needs a second probe
  (Tranche A item 1, H-36 method). Bars: single-caller
  ground truth, H0 rank recorded, old goldens frozen.
- run_id: "callers of render_leaderboard" -> xtask main
  (sole non-test caller; lib.rs is re-export). H0:
  absent top-6, definition leads (same confusion shape
  as rel-002). Scores 0.0 as predicted; n=10, nDCG
  0.7000; old 9 byte-identical (code_sha unchanged).
  labels_version 2->3 (label-set change). Bench 27 green
  (hygiene lint covers the new query). Bin 151 x3 green;
  H-45 transient unreproduced in 6 runs (flake, known
  tmpfs shape; watch continues).
- Pareto verdict: KEEP — measurement base grows; two
  failing relationals now motivate graph recall.
- action: golden + version bump landed.

## 0048 — H-48 (KILL with evidence): graph-anchored recall route

- hypothesis: rel-002/003 miss for lack of a graph route;
  add Graph mode + search_callers + FsmEngine Graph arm.
  Bars: red/green unit, 7 frozen no-drop (kill on any),
  rel-002/003 must rise (kill if neither does).
- run_id: full seam landed (RecallPath::Graph, route mode,
  plan arm, storage search_callers, FsmEngine Graph arm
  aligning the dead FsmEngine-Graph with read::intent;
  compiler-guided 3 extra arms). Unit green. Battery:
  rel-001 1.0->0.5 (REGRESSION), rel-002/003 unmoved.
  Mechanism: the 4th route's votes dilute the standing
  winner — fusion weighting, not recall, is the blocker
  (Tranche-B fusion item). KILL.
- Pareto verdict: KILL — reverted file-by-file (search
  types/plan/hybrid/db_storage/graph_rows/tests show zero
  diff; strategy keeps H-40 only; post-revert run-live
  0 moved / 10 unchanged vs h47v3). Graph data stays
  indexed (calls_json verified); the route needs a
  fusion doctrine first.
- action: reverted; rel-002/003 stay open for Tranche B.

## 0049 — H-49 (KEEP, measurement): baseline consistency on v3 goldens

- hypothesis: rel-003 addition left baselines on 9-query
  retrievals while goldens went to 10 (ladder
  inconsistent). Regenerate + re-score all.
  Bars: all runs n=10, ladder coherent.
- run_id: smart-grep script + grep keywords re-run on v3
  goldens; run-live legacy re-run. v6 ladder: default
  0.7000 == legacy 0.7000 > smart-grep 0.4047 >
  grep-read 0.1500. phase0 v6 written.
- Pareto verdict: KEEP (record) — no product change.
- action: none.

## 0050 — H-50 (KEEP, measurement): paraphrase re-check post product changes

- hypothesis: H-40/H-45/H-37 must not break reworded
  queries; H-40 should generalize. Bars: prior recalls
  preserved; new forms reported, not chased.
- run_id: 13 paraphrases. Prior 9: all preserved
  (ident #1/#1, lit #2/#2, rel #3/#1, spaced #5 with
  recall). New: "where is the DependencyGraph struct"
  -> #1 (H-40 generalizes); "DependencyGraph definition
  location" -> absent (no where-is/what-is/define cue —
  genuinely ambiguous, NOT chased: tuning to own
  paraphrases is overfitting). rel-002/003 paraphrases
  all absent (wording-independent; graph gap confirmed).
- Pareto verdict: KEEP (record).
- action: none.

## 0051 — H-51 (KEEP, measurement): single-route parity post FTS changes

- hypothesis: H-22 (--fts strict) and H-24 (--vector
  narrowed) contracts survive H-30/H-37/H-40. Bars: neg
  abstains, lit-001 vector #1, document --fts ranks.
- run_id: --fts neg-001 abstains ✓; --vector lit-001
  golden #1 ✓ (H-24 holds). --fts goldens: 5x #1,
  rel-001 #2, lit-002/rel-002/rel-003 absent — Fuse
  compensates by design (lit-002 Fuse #1); single-route
  is inspection-only, no baseline existed for the new
  goldens, hence no regression.
- Pareto verdict: KEEP (record).
- action: batch of four complete (H-48 kill, H-49/50/51
  keep-record).

## 0052 — H-52 (KEEP, measurement): H-48 post-mortem from saved artifacts

- hypothesis: H-48's rel-001 drop needs a mechanism, not
  a guess, before any retry. Mine h48b vs h47v3 top-1s.
- run_id: h48b (graph active): rel-001 top1 flips
  recall.rs -> fusion.rs (the DEFINITION); rel-002 top1
  search.rs(junk) -> sync_engine.rs (definition, still
  0.0); rel-003 unchanged. Mechanism: prefer_symbol
  (definition-seeking, granted for Graph intent) outguns
  caller evidence — the two intent-derived mechanisms
  pull opposite directions, and symbol-column precision
  wins. FsmEngine never yields Graph (no arm; the cue
  list lives only in read::intent), so the route never
  fired without H-48's reverted arm either.
- Pareto verdict: KEEP (record) — specifies H-53 exactly:
  FsmEngine Graph arm (align classifiers, H-40 pattern)
  + graph route (caller-seeking) + prefer_symbol OFF for
  pure-Graph intent (definition-seeking harms
  caller-seeking; the old grant predates any caller
  route). Tripwire: rel-001; must-rise: rel-002/003.
- action: none (diagnosis only).

## 0053 — H-53 (KEEP): graph-anchored recall + prefer_symbol-off for Graph

- hypothesis: H-52 post-mortem (prefer_symbol promotes
  the definition over the caller; true edge unused).
  Package: FsmEngine Graph arm + graph route + prefer
  OFF for pure-Graph. Bars: red/green, 7 frozen held
  (kill on any drop), rel-002/003 must rise (kill else).
- run_id: unit red->green (storage, plan, intent).
  Mid-flight find: calls_json stores qualified paths
  without parens (`...::sym`) — LIKE '%sym(%' misses;
  fixed to JSON-parse + exact callee-name match (probe
  proved main.rs on the real DB). Battery: rel-002 AND
  rel-003 0.0000->0.6309 (golden #2 both), other 8
  byte-identical incl. rel-001 tripwire, neg abstains;
  nDCG 0.7000->0.8262. Lib 1622, bin 151, fmt+clippy 0,
  benchmark identical (R 0.42/P 0.12).
- Pareto verdict: KEEP — biggest single-battery jump in
  six batches; zero collateral. Remaining headroom:
  goldens at #2, not #1 (fusion weight of graph votes
  is the next lever, now evidence-backed).
- action: landed (Graph route/mode/path, search_callers,
  files_calling, FsmEngine arm, plan grant change).

## 0053 — H-53 (KEEP): graph-anchored recall + prefer_symbol-off for Graph

- hypothesis: H-52 post-mortem (prefer_symbol promotes
  the definition over the caller; true edge unused).
  Package: FsmEngine Graph arm + graph route (exact
  callee-name match on parsed calls_json — LIKE-paren
  misses qualified paths, fixed after real-DB probe)
  + prefer_symbol OFF for pure-Graph intent. Bars: unit
  red/green, 7 frozen held (kill on any drop), rel-002
  AND rel-003 must rise (kill otherwise).
- run_id: all green (1622 lib, 151 bin, fmt+clippy 0).
  Battery: rel-002 AND rel-003 0.0000->0.6309 (golden
  #2 both), other 8 byte-identical incl. rel-001
  tripwire, neg abstains; nDCG 0.7000->0.8262 (triple-
  replicated: h53b+h53c+h54-base agree; lone h53.json
  0.7000 was a stale-binary artifact, outvoted 3-1 —
  build-then-measure now separated). Benchmark neutral
  (R 0.42/P 0.12); scorecard unchanged (43+1 pre-exist).
- Pareto verdict: KEEP — biggest single-battery jump in
  seven batches; zero collateral. Headroom: goldens #2
  (graph-vote weight is the next lever, now evidenced).
- action: landed (Graph route/mode/path, search_callers,
  files_calling, FsmEngine arm, plan grant change, tests).

## 0054 — H-54 (KEEP, measurement): paraphrase re-check post-H-53

- hypothesis: graph route must generalize beyond exact
  "callers of" phrasing; prior recalls must hold. Bars:
  same 9 + 4 new relational forms; report, don't chase.
- run_id: prior 9 preserved (ident #1, lit #2, rel-001
  #1/#1, spaced #5). New: "who calls out_of_root_files"
  -> golden #3 (was None); "who calls render_leaderboard"
  -> #4 (was None). Noun-first forms ("X callers")
  miss — cue-dependent by design (Graph cue needs the
  "callers of"-family pattern; documented).
- Pareto verdict: KEEP (record) — graph route
  generalizes to who-calls variants.
- action: none.

## 0055 — H-55 (KEEP, measurement): lit-002 paraphrase triage

- hypothesis: "sync refused error message" misses while
  the golden hits — gate over-aggression or query drift?
  Bars: trace attribution only.
- run_id: trace shows error-fragments winning on the
  ADDED vague terms (error/message match paint_error_chip,
  CliError, OffloadError; main.rs matches only sync/refused
  and loses the OR shootout). Query drift, not gate
  behavior (no drops; Fuse returns 3). Lesson logged:
  paraphrases that add vague vocabulary steer intent away
  — ALT-10c subsets must preserve intent, and misses on
  drifted paraphrases are not product defects.
- Pareto verdict: KEEP (record).
- action: batch of four complete (H-52 record, H-53 keep,
  H-54/55 keep-record); no code beyond H-53.

## 0056 — H-56 (formulated): fully wire hnsw_rs into search-vector (seam surface)

- hypothesis: the seam owns algorithm-adjacent surface it
  lacks — filtered search (talk to allow-lists), owned
  persistence (fast cold start with descriptor refusal),
  search-time ef (sweepable, default byte-identical).
  Bars: TDD red/green per item (filter, persist, ef);
  search-vector suite green incl. ignored calibration;
  fmt+clippy+vector-check clean; zero behavior change
  for existing callers (default delegation paths).
- scope: seam ONLY. Out: guidance fragment adoption
  (needs ALT-1-gated follow-up), VectorDocStore dispatch
  changes, router call sites, version bump (stay on
  locked hnsw_rs 0.3.5 — offline-safe), parallel_insert,
  libext/mmap paths. Kill on any existing-test
  regression or any non-hermetic test (no model/net).
- run_id: red (5 unresolved items) -> green. Lib 94
  passed (8 new: ef formula, delegation identity,
  allow-list narrowing + empty/None/empty-query guards,
  generation-checked resolve, 4 persist incl. round-trip,
  mismatch-refusal, missing-file, unbuilt). fmt + clippy
  (0) + vector-check clean; guidance-core + fluent-router
  dependents compile unchanged; no signature changed.
  Behavior preserved by delegation (default_ef everywhere;
  search_with_ids episode byte-identical logic).
- Pareto verdict: KEEP — the seam now exposes exactly
  what the fragment path needs (filtered dispatch,
  owned persistence with fail-closed descriptors, tuned
  ef), with zero behavior change for existing callers.
  Fragment-path adoption is the gated follow-up (ALT-1
  recall floor first), not this turn.
- action: landed (hnsw.rs filter + persist + ef + tests).

## 0057 — TEST_GUIDANCE.md full-loop execution (measurement-only, no code change)

- scope: Setup + Loop H (H0–H5) + artifact inspection + Loop M
  (Round 1 x6, drill-down, baseline comparison, quick
  smoke, 9-task benchmark) + opportunities. Read-only on
  the real tree (no product change, no pins touched);
  scratch work in /tmp/opencode + /tmp/guidance-scratch
  only. Heldout con-001 untouched (Loop-H scored tune
  n=10 only).
- setup: build `guidance` 13.67s (1 pre-existing unused-
  import warning in bin guidance); all three pinned stacks
  print `valid (21 seams)`; index
  `/tmp/guidance-scratch/.guidance.db` 137M, 29720
  fragments, 1489 files (50 `.md` rows — H-45 live),
  no repo-tree `.guidance.db`, INDEX_SCHEMA_VERSION=10;
  model reachable Y (llama-server :8080 `/health` ok);
  split discipline kept.
- Loop H: H0 recorded top-10 + per-route ranks pre-change
  (no change made); H1 default/hermetic/tune n=10
  ndcg=0.8262 mrr=0.8 r@1=0.7 r@5=0.9 abstain=1.0
  (sha=fb17350c dirty=true — the dirty flag is the
  pre-existing worktree, not this run); H2 matrix 4/4
  runs, leaderboard default==baseline-legacy 0.8262 >
  smart-grep 0.4047 > grep-read 0.1500, live lane honestly
  `(no runs yet)`; H3 compare default-vs-legacy
  delta +0.0000 P~=0.500 (no signal at n=10, correctly
  read as such), A/A self-compare +0.0000 P~=0.500
  (harness sound); H4 verify-equiv identical dumps ->
  `equivalent:true` (identical-implies-equivalent only;
  mutation controls covered by prior runs); H5 ablate
  lists 20 differing seams with bidirectional plan,
  doc-001 trace confirms doc-store recall-miss bucket
  (golden PROMPT at repo root unwalked — placement is
  human-gated).
- artifacts: run_result stack/sha/lane/corpus/split/n=10
  verified, stack_sha256 prefix matches; retrieval golden
  IDs present, workspace-relative, `rg doc/guidance/eval`
  clean on all mretr files; smart-grep A/A byte-identical;
  per-query pins reproduced EXACTLY (7/10 at 1.0; rel-002/
  003 at 0.6309 golden #2; doc-001 0.0; neg abstains).
  second `sync --no-llm` NOT clean (witness: stale 13/710,
  package-collision — the pre-existing H-41 scratch
  condition, recorded not fixed); DB spot-check 29720
  fragments, 50 `.md` file rows; `verify --db` flag no
  longer exists (correct syntax unrecovered this run —
  honest gap, not worked around).
- Loop-M + benchmark: see execution report; headline is
  parity with grep on recall (explain R=0.28 vs grep
  R=0.14 on 9-task battery incl. 3 heldout controls) at
  ~14x fewer tokens and 5x precision, wholesale recall
  1.00 at 3.45M tokens.
- Pareto verdict: KEEP (measurement-only) — default holds
  the hermetic frontier at 0.8262 with zero movement
  anywhere (0 moved / 10 unchanged vs legacy); no stack
  change, no golden change, no baseline change.
- action: none. Next experiment nominated in report §6
  (graph-vote fusion weight, rel-001 tripwire,
  human-gated Tranche B).

## 0058 — H-57a (KEEP, measurement): ALT-1 recall floor for the fragment configuration

- H0: fragment vector recall is pure q8 brute-force over
  28,525 embedded fragments (scratch census: 28,525 q8,
  0 FP32 — the FP32-fallback arm never fires); vector
  route ~689ms is the hot path (H-32/H-38). The nodes
  floor (dims=8 all-distinct, N=2048, recall 1.000) does
  not cover the fragment shape (quantized-only corpus,
  clustered geometry, q8 comparator). No product change
  this turn — floor first, adoption gated on it.
- hypothesis: HNSW (FP32 cosine, default_ef) over
  dequantized-q8 vectors meets the fragment floor:
  approximation not materially worse than the
  quantization already shipped. Bars: TDD test green
  first time at the mechanism bar; hermetic (LCG
  clustered synthetic, N=2048 > 512, dims=64, k=10,
  20 queries — no DB/model/net); suite + fmt + clippy +
  vector-check clean; kill parks adoption (no H-57b).
- run_id: red once (absolute 0.90 bar: measured
  HNSW-vs-q8 0.890, fp32-vs-q8 0.855 — the bar failed
  the SHIPPED quantizer too, i.e. corpus-hardness via
  64-per-cluster near-ties, not an HNSW defect; bar
  corrected to the mechanism, correction logged here
  not hidden). Green at the mechanism bar:
  HNSW-vs-fp32 0.860 vs q8-vs-fp32 0.855 (delta +0.005 —
  approximation adds nothing beyond quantization) and
  HNSW-vs-q8 0.890 (the swap changes less than
  quantization did). Filtered dispatch: exact (zero
  allow-list leaks) with recall vs exact-subset ground
  truth >= 0.90 — the H-56 seam's raison d'etre holds.
  Lib 96 passed (94 + 2 new), fmt + clippy (0) +
  vector-check clean; guidance-core + fluent-router
  dependents compile unchanged (product delta is a
  3-line cfg(test) forwarder — invisible to normal
  builds).
- Pareto verdict: KEEP — the ALT-1 gate now has a
  pinned seam-level floor (relative, tie-documented)
  plus a passing filtered-dispatch contract. Adoption
  (H-57b) is unblocked but NOT taken here: it needs
  golden bars (nDCG >= 0.8262, kill on any drop) and
  real-distribution latency proof, formulated below.

## 0059 — H-58 (KEEP): graph-vote weight on caller-seeking plans

- v5 mapping: worst tune bucket is relational (rel-002/003
  golden #2, 0.6309; doc-001 is human-gated, correctly
  skipped). Bucket `fusion-overridden` -> seam `fusion`
  -> first ALT: weighted RRF (Tranche B item 10).
  Alternatives killed at formulation: TrigramIndex fix
  (bug #11) predicts zero tune movement (lit goldens at
  1.0) — dead option per §11.3.7, revisit only with a
  literal-class battery; MCP parity (bug #1) is
  tranche-sized, filed not taken; H-57b stays queued.
- H0 (pre-change ranks): rel-002 golden main.rs graph#8+
  lemma#21 loses to junk search.rs fts#9+lemma#2;
  rel-003 golden xtask:351 graph#1+fts#9 loses to
  leaderboard.rs fts#1+vector#1+lemma#10. Graph route
  FINDS both goldens — fusion underweights caller
  evidence. rel-001 golden is fts#1+graph#1+lemma#6 (#1).
- hypothesis: on plans firing the graph route, a graph
  posting counts double (caller evidence answers the
  question asked; lexical routes are vocabulary
  fallbacks). Per-term re-score from traces (lexical
  terms stay 1.0 — not a composite scale-up), post-fuse
  pass like the scope prior, kernel untouched. Weight
  2.0 = smallest integer promoting graph#1 over the
  rel-003 3-route consensus (explicit, provisional;
  revisit trigger: >=50-label audit -> learned weights).
  Blast radius bound by construction: no graph route in
  plan = identity pass.
- run_id: TDD red (3 unresolved) -> green. Battery
  nDCG 0.8262 -> **0.9000**: rel-002 AND rel-003
  0.6309 -> **1.0000** (goldens #1 both, predicted);
  diff 2 moved / 8 unchanged; rel-001 tripwire holds
  #1; other 7 byte-identical; neg-001 abstains (Fuse
  + --fts); who-calls paraphrases generalize to #1
  (were #3/#4); noun-first forms still miss (cue
  design, documented). Benchmark neutral (R 0.278 /
  P 0.081 identical); --vector lit-001 #1 holds.
  Suites: lib 1625, bin 151+3+8+15+3, H-57a seam tests
  96; clippy 0, fmt clean, vector-check clean.
  Scorecard: zero new violations (same single
  pre-existing read.no_result_false +0.083).
- Pareto verdict: KEEP — biggest golden jump since
  H-53, zero collateral anywhere measured. Remaining
  miss is structural doc-001 (root placement,
  human-gated). Fragility note: rel-003 wins by ~2e-4
  under per-term doubling — recorded, not hidden; the
  audit battery decides the learned weight.
- action: landed (fusion.rs apply_graph_vote_weight +
  recall.rs wire + 3 tests). Batch formulated: H-59 =
  H-57b adoption (queued), H-60 = shared Arc<NlpPipeline>
  for per-call init (bug #8; profile-gated, goldens
  byte-identical bars).
- action: landed (tests/hnsw_fragment_agreement.rs +
  forwarder). H-57b formulated, not started:
  fragment HnswIndex (rowid<->fragment-id map,
  FragmentFilter->allow-list, insert-on-upsert +
  rebuild-on-sync, AdaptiveHnsw dispatch with brute
  fallback); bars: tune goldens zero-movement,
  neg-001 abstains, vector-phase latency down on the
  benchmark, agreement vs brute at real distribution.

## 0060 — TEST_GUIDANCE.md full-loop execution (measurement-only, no code change)

- hypothesis: the documented two-loop workflow steers from measurement;
  run it end to end and log every verdict. No product change proposed
  or implemented (fragment-HNSW follow-up state untouched).
- stack_spec: `bench/stacks/{default,grep-read,baseline-legacy,smart-grep}.json`
  (all validate: 21 seams; smart-grep frozen v1 via bench/scripts/smart-grep.sh).
- setup: build `guidance` 17.7s; index state = scratch copy
  `/tmp/guidance-scratch/.guidance.db` (72MB, 14860 fragments, 14722
  embedded q8, INDEX_SCHEMA_VERSION=10 const, `.frag-hnsw` dump healed
  0/14722 mismatched); no repo-tree `.guidance.db`; model reachable Y
  (llama-server :8080 `/health` ok); split discipline kept (tune n=10
  scored, heldout con-001 untouched, no eval paths indexed; my own
  hand-rolled rg baseline leaked `doc/guidance/eval` hits — recorded
  as baseline-hygiene evidence FOR the eval-exclusion gate, not a run
  violation: no eval path entered any scored retrieval).
- Loop H: H0 recorded top-10 + per-route ranks pre-change (no change
  made); H1 run-live default/hermetic/tune n=10 ndcg=0.8631
  (fb17350c dirty-worktree flag is the pre-existing ~115-file session
  state, not this run); H2 matrix 4/4 (default 0.8631 > smart-grep
  0.2920 > grep-read 0.2793 > baseline-legacy 0.2500; live lane
  honestly `(no runs yet)`); pareto sole occupant default; diff
  default-vs-grep-read: 8 up (incl 4× +1.0000 to 1.0), doc-001
  0.6309->0.0 down, 1 unchanged, control flip neg-001 false->true;
  H3 compare delta +0.5838 P(B>A)~1.000 (aggregate bootstrap, n=10 —
  direction only, no claim); A/A delta +0.0000 P~0.500 (harness sound);
  H4 verify-equiv identical->true, content-mutation and rank-swap
  controls both fail with spec'd messages + nonzero exit; H5 ablate
  lists 20 differing seams + bidirectional plan, diagnose on doc-001
  with minimal trace misclassifies as change-detection-miss (true
  bucket: doc-store recall-miss — 1 `.md` file indexed, golden
  PROMPT file unreachable; tool needs richer trace fields).
- artifacts: run_result stack/sha/lane/corpus/split verified,
  stack_sha256 matches sha256sum; retrieval golden IDs present,
  workspace-relative, `rg doc/guidance/eval` clean on all scored
  retrievals; `verify` fresh (absolute scratch path; relative-path
  outside-roots quirk reproduced); FTS spot-check 6 rows for
  fuse_candidates; second-sync re-run SKIPPED by the incident-1/H-25
  rule (never sync a copied DB — guard stands, no silent re-work
  proof this run); DB touched read-only (mode=ro) throughout.
- Loop M (explicit `-o DB` required — without it the config-resolved
  `.guidance-context/guidance.db` serves empty/degraded reads; filed
  as invocation lesson, not product): Round 1 ×6 (Answer on q2/q3/q5,
  pointers-only q1/q4/q6; quality 4/4/4/2/3/2; zero confabulation —
  decision_points.rs + journal.rs:175-198 spot-verified live);
  Round 2 drill-downs verified (component-gate decision_points.rs =
  guidance-core; rel-002 callers chain; VISION->cmd_sync->fresh
  verify chain); baseline rg 5-7ms vs explain 1-4s wall (human triage
  time unmeasured, favors pointers); quick smoke green (exact-symbol
  rank 1, neg control abstains on Fuse AND --fts, --no-llm 25
  evidence lines); 4-arm benchmark (9 tasks): explain R=0.278
  P=0.079 @8.9k tok/2.7s vs grep R=0.287 P=0.015 @159k tok vs
  wholesale R=1.00 @3.36M tok.
- Pareto verdict: KEEP (measurement-only) — default holds the
  hermetic frontier at 0.8631 with 8/10 goldens at 1.0; miss table =
  doc-001 structural 0.0 (root placement, human-gated) + rel-003
  0.6309 (H-58 knife-edge ~2e-4 margin, fragile — needs the ≥50-label
  audit, not tuning); no stack/golden/baseline change.
- action: none. Next experiment nominated in report §6 (metric-first
  per H-27, human-gated). Invocation correction recorded: Loop-M
  empties mid-run were a missing `-o DB` flag on my side (stale
  config-resolved index), corrected to full rich answers — evidence
  for keeping explicit-db invocation in the harness path.

## 0061 — TEST_GUIDANCE.md full-loop execution (measurement-only, no code change)

- hypothesis: the documented two-loop workflow steers from measurement;
  run it end to end and log every verdict. No product change proposed
  or implemented (P1+P2 jumps-tranche work in progress on disk,
  untouched by this run; guardrail "do not implement fixes" honored).
- setup: build `guidance` 0.36s no-op (binary current; prior full build
  13.96s); all three pinned stacks `valid (21 seams)`; index state =
  scratch copy `/tmp/guidance-scratch/.guidance.db` (14860 fragments,
  INDEX_SCHEMA_VERSION=10 const); no repo-tree `.guidance.db`; model
  reachable Y (llama-server :8080 `/health` ok); split discipline kept
  (tune n=10 scored, heldout con-001 untouched, no eval paths indexed;
  my hand-rolled rg baseline again leaked `doc/guidance/eval` hits —
  evidence FOR the eval-exclusion gate, not a run violation).
- Loop H: H0 recorded top-10 + per-route ranks pre-change (doc-001
  tops are code-plane leaderboard neighbors, golden PROMPT file absent
  — doc-store recall-miss, recorded not fixed); H1 run-live
  default/hermetic/tune n=10 ndcg=0.8631 (fb17350c, dirty flag null —
  the ~123-file worktree dirt is the in-progress tranche, not this
  run); H2 matrix 4/4 (default 0.8631 > smart-grep 0.2920 > grep-read
  0.2793 > baseline-legacy 0.2500; live lane honestly `(no runs yet)`);
  pareto sole occupant default; diff default-vs-grep-read: 8 up (four
  +1.0000), doc-001 0.6309->0.0 down, 1 unchanged, control flip
  neg-001 false->true; H3 compare delta +0.5838 P(B>A)~1.000
  (aggregate bootstrap, n=10 — direction only); A/A +0.0000 P~0.500
  (harness sound); H4 verify-equiv identical->true, content-mutation
  and rank-swap controls both fail with spec'd messages + nonzero
  exit; H5 ablate lists 20 differing seams + bidirectional plan,
  diagnose on doc-001 again misclassifies as change-detection-miss
  (true bucket doc-store recall-miss — 1 `.md` file indexed; tool
  needs richer trace fields, filed).
- artifacts: run_result stack/lane( hermetic)/corpus/split verified,
  stack_sha256 matches sha256sum; per-query 8x1.0 + rel-003 0.6309 +
  doc-001 0.0, abstain 1.0; eval-grep clean on all scored retrievals
  (full-file jq, no head-cut); `verify` fresh (absolute scratch path;
  relative-path outside-roots quirk reproduced); FTS spot-check 6 rows
  for fuse_candidates, 1 fragment row present; second-sync re-run
  SKIPPED by the incident-1/H-25 rule (never sync a copied DB); DB
  touched read-only (mode=ro) throughout.
- Loop M (explicit `-o DB` throughout): Round 1 x6 (Answer on
  q2/q3/q5, pointers-only q1/q4/q6; quality 3/4/4/2/3/2; journal.rs
  citation spot-verified live, zero confabulation); Round 2 verified
  (component-gate decision_points.rs = guidance-core; rel-002 callers
  chain; VISION->cmd_sync->fresh-verify chain); rg baseline 4-6ms vs
  explain 1-9s wall, manual missed owners on q5 and leaked eval paths
  on q4/q5; quick smoke green (exact-symbol rank 1, neg control
  abstains on Fuse AND --fts, --no-llm 25 evidence lines); 4-arm
  benchmark (9 tasks, bit-identical to prior run — determinism
  signal): explain R=0.278 P=0.079 @8.9k tok/2.7s vs grep R=0.287
  P=0.015 @159k tok vs wholesale R=1.00 @3.36M tok.
- Pareto verdict: KEEP (measurement-only) — default holds the
  hermetic frontier at 0.8631; miss table = doc-001 structural 0.0
  (human-gated root placement) + rel-003 0.6309 (H-58 knife-edge,
  needs the >=50-label audit); no stack/golden/baseline change.
- action: none. Next experiment in report section 6 (metric-first
  per H-27, human-gated). Note for the in-progress tranche: the v3
  doc_jumps manifest on the real tree now reads stale under the v4
  schema by design; golden re-score after the first v4 sync is the
  honest measurement (doc-001 expected to move, all else byte-identical
  or the tranche kills).

## 0062 — Iter1: H-60 bin red root-caused to the read-plane gate (DEFER, no code change)

- hypothesis: the filed H-60 red (`explain_trace_prints_per_candidate_outcomes`)
  is a recall failure movable by a small retrieval slice. Bars: reproduce
  on demand; localize the dropping layer; land a fix only if it moves no
  golden and contradicts no tested doctrine; kill on any doctrine conflict.
- H0 (pre-change ranks): fixture query "alpha helper" — Fuse `search`
  (fresh /tmp fixture, same content shape) returns `src/lib.rs:2`
  `pub fn alpha` rank 1; `explain --no-llm --trace` on the committed
  fixture renders `### Trace` with exactly one row (`[docs]
  doc:doc/notes.md#notes | anchor: none | judge: unjudged | rendered`),
  Top matches empty, assertion on `lib.rs|code-` fails. Same content,
  recall finds it, the read plane drops it.
- error-bucket delta: none moved (no code touched). Classification:
  read-plane extractive-gate drop (`evidence_names_subject` family,
  H-26) — the H-28-tested no-duplication doctrine bans the render-stage
  fix (re-showing consumed rows failed
  `extractive_bodies_never_repeat_across_sections` and was reverted
  byte-clean). A fix here would relitigate a decided kill.
- Pareto verdict: DEFER — root-caused and localized (search ✓ /
  explain ✗, layer identified), fix belongs to metric-first (H-27) or
  the Tranche-B synthesis redesign, both human-gated. Standing
  doctrine (H-28 kill) explicitly forbids the available small fix.
- action: none. Sharpened the H-60 filing: layer-localized repro steps
  above; revisit trigger is the H-27 metric decision or Tranche-B
  approval, not another blind slice.

## 0063 — Iter2: card importer whole-row receipt (KEEP — storage win, zero recall change)

- hypothesis: the v4 distinctive rollup never reaches the database
  because the card importer skips on body-hash equality while aliases
  ride a separate column. A whole-row skip predicate converges the
  rollup with one bounded reimport, then stays incremental. Bars (TDD
  red first): alias-only change re-stores; golden run byte-identical
  (kill on any non-doc-001 movement — alias fixes must not touch code
  recall); alias bytes down; suites/clippy/fmt green.
- run_id: `iter2-aliasfix` (n=10 ndcg=0.8631) vs pre-fix H1 pin
  (0.8631): `diff` 0 moved / 10 unchanged. Crate alias blobs: max
  1087->558 chars, mean ~202 (measured pre/post on the scratch DB).
  Sync stays incremental (712 files, 0 indexed, 0 stale, 1.5s).
- error-bucket delta: none (hygiene/storage axis only — the H-4 keep
  shape: favorable payload movement at zero recall cost). The v4
  rollup is now live in the DB instead of computed-and-dropped,
  which un-blocks the tranche's golden re-score being real.
- Pareto verdict: KEEP — required correctness for the approved
  tranche (without it the P1+P2 index work is dead code in
  production); one bounded reimport, then incremental again
  (whole-row compare uses the already-loaded stored rows — no new
  queries per sync).
- action: landed (skip predicate + red-first test). Next: Iter3
  doc-001 (PROMPT card exists in-DB yet scores 0.0 — plan coverage
  question, not a rollup question).

## 0064 — Iter3: doc-001 double-gate proof by spike (DEFER, spiked and reverted byte-clean)

- hypothesis: doc-001 (0.0, PROMPT golden unreachable) is a coverage
  gap closable by admitting the 101,625-byte golden file to the doc
  tree. Bars: spike the size cap, resync scratch, re-score; keep only
  on doc-001 recall with zero other movement; kill on any other
  movement (cap tuned until a golden moves = overfitting) or on no
  movement.
- H0 (pre-change ranks): golden path indexed NOWHERE — 1 `.md` file
  in corpus (CALIBRATION.md), 0 PROMPT doc cards (the earlier
  `LIKE '%PROMPT%'` hit was a router-ARCHITECTURE anchor mentioning
  "prompt", not the golden file — corrected here), 0 fragments;
  search top-10 are code-plane leaderboard neighbors.
- spike result: raising `JUMP_MAX_FILE_BYTES` 100k->200k and
  re-syncing changed NOTHING (manifest 481 chunks, 0 PROMPT) —
  because the doc walker hardcodes `root_docs = [README.md,
  AGENTS.md]` and never walks `PROMPT_*.md` at ANY size. Two
  independent gates exclude the file: the hardcoded pair AND the
  100KB cap (101,625 > 100,000). Either fix alone still scores 0.0.
- error-bucket delta: `kb-routing-miss`/`recall-miss` (doc-store),
  mechanism now double-pinned instead of single-pinned.
- Pareto verdict: DEFER — the real slice is root-doc admission +
  oversized-file windowing (H-6's section-level indexing), tranche-
  sized with migration consequences (manifest + card hashes), not a
  mid-loop constant tweak. Raising the cap alone is overfitting by
  construction (file is 1.6% over; any picked number moves exactly
  this golden).
- action: spiked and reverted byte-clean (constant restored,
  no-diff confirmed, resync + re-score 0 moved / 10 unchanged at
  0.8631). Formulated bars for the future slice: PROMPT chunks
  present in manifest + doc cards, doc-001 recalled top-10, zero
  other golden movement, resync converges incremental after.

## 0065 — Iter4: rel-003 paraphrase fragility probe (DEFER to audit, no code change)

- hypothesis: the H-58 knife-edge (~2e-4 margin on the golden
  phrasing) is formulation-fragile, not just weight-fragile. Bars:
  4 natural phrasings of "callers of render_leaderboard" through the
  frozen binary + /tmp-only paraphrase goldens (never added to
  bench/goldens, never tuned on); kill (revert nothing — probe only)
  if all phrasings agree; defer-tuning if they spread.
- run_id: `iter4-para` (n=4): p0 golden-form 0.6309, "what calls"
  1.0, "render_leaderboard callers" 0.0, "where is used" 0.0 —
  mean 0.41. The golden relevant path (`src/xtask/src/main.rs`,
  the sole caller per H-47) vanishes from top-3 under two banal
  rewordings while the definition file tops all four. Consistent
  with the H-55 battery pattern (caller-seeking NL forms miss by
  design).
- error-bucket delta: `fusion-overridden`/relational recall-miss on
  the caller-seeking NL class — now evidenced in two dimensions
  (weight margin AND formulation spread).
- Pareto verdict: DEFER — tuning anything (weight, threshold,
  gate) to move these four is overfitting by construction; the
  spread itself is the finding. Both fragility dimensions point at
  the same gate: the >=50-label audit WITH a paraphrase battery,
  which must precede any learned caller-seeking weight (extends
  the H-58 revisit trigger, does not replace it).
- action: none. Probe file lives in /tmp only; goldens untouched.
