# zg 0.2.2 vs guidance — rigorous comparison benchmark

Date: 2026-09-10 (re-pinned after iterations 1–8, see §6). Raw data:
`/tmp/zg_guidance_bench/results.jsonl` (one JSON record per run:
wall time, peak tree RSS, exit code, full stdout).

## Protocol

- **Harness** (`measure.py`): cold process per run; wall time via
  `time.monotonic`; peak RSS = max over 2 ms polls of summed `VmRSS`
  across the whole process tree (`/proc/<pid>/task/*/children` walk,
  no fork). No floors, no truncation of timings.
- **Corpora**: (1) `/tmp/p6ab` fixture — 8 Rust + 6 TS + 1 Markdown +
  2 CJK files, both tools pre-indexed; (2) `/tmp/bench-scale`,
  deterministic generated corpus — 120 Rust + 30 TS + 10 Markdown
  (160 files, `gen_scale.py`), fresh-indexed by both tools during the run;
  (3) `/tmp/bench-real` — bounded real-code subset, 300 `.rs` files
  copied from this monorepo (`src/` alphabetical head), indexed by both
  tools during the run (see §7).
- **Like-for-like evidence**: zg's vector route is verified ENGAGED in
  every fused record (stdout carries `matchedBy=vector` on all hits;
  ~1.2 s wall = per-invocation model load). Inflection verdicts below
  therefore compare guidance L1+L2 against zg's actual best case
  (L1+L2+L3), not a lexical proxy.
- **Reps**: fresh index ×2 (index dirs wiped first), no-op re-index ×3,
  each query ×5 per tool per route.
- **Routes**: L0 (`zg query --rg Q` vs `guidance search --rg Q`) and
  fused (`zg query --fuse Q --limit 10` vs `guidance search Q --fuse
  --limit 10`). guidance fused = FTS+lemma (no embedding backend
  configured — L3 absent by setup, not by failure); zg fused = FTS+vector.
- **Ground truth**: `rg -l --fixed-strings` for literal queries;
  hand-verified morphological sets for inflected queries
  (`functions`→6 svc files containing `function`;
  `runners`→`docs/overview.md`).
- **Quality metric**: file-level hit@5 / recall / P@5 parsed from stdout
  (path mentions, order-preserving dedupe).
- **Harness note**: `measure.py` originally polled `Popen.poll()` with
  piped stdout — outputs over the 64 KiB pipe buffer deadlock it
  (found during the §7 round: 6 fused records on real code never
  completed). Fixed by draining pipes on a reader thread from spawn;
  all `results.jsonl` records completed pre-fix (small outputs) and are
  unaffected. `root_hwm` in pre-fix records reads 0 (sampled after
  exit); post-fix it is sampled live. `peak_tree_rss` is unaffected.

## 1. Speed (median wall over reps)

| Operation | zg 0.2.2 | guidance | Ratio |
|---|---|---|---|
| Fresh index, 160 files | **2.209 s** (2.198–2.221; 160 added, 370 entities) | **4.092 s** (0.100 index + 3.992 sync, 160 fragments) | zg **1.9× faster** |
| No-op re-index | **1.278 s** (1.277–1.345) | **0.904 s** (0.057 index + 0.847 sync; 160 fragments + 121 nodes skipped) | guidance **1.4× faster** (iter.7–8 gates) |
| L0 query (all 11 queries) | 0.276–0.354 s | **0.010–0.031 s** (full-drain on broad queries) | guidance **~10–30× faster** |
| Fused query (all 11) | 1.196–1.288 s | **0.792–0.839 s** | guidance **~1.5× faster** |

Re-index detail: zg converges toward scan-only on warm index; guidance
`index` converges too (0.057 s warm) and `sync` now change-gates BOTH
write paths (iter.7 fragment gate: "160 unchanged skipped"; iter.8
node-sync gate: "Synced 0 nodes"). Warm-sync residual ≈ 0.85 s
synthetic / 0.90 s real — re-attributed by strace this round: NOT the
node rebuild (gating it saved only ~11 ms synthetic / ~183 ms real on
2187 nodes; the rebuild was already cheap, its value is skipped write
churn). 88% of measured syscall time sits in `futex` (0.41 s over 217
calls): per-invocation fixed costs — Tokio runtime + AST/DB pool
build/teardown, `NlpPipeline::en_default` construction, two
`GuidanceDb::open`s — dominate the residual, scaling weakly with
corpus size (0.85 s at 160 files vs 0.90 s at 300). Fresh ingest is
unchanged (no rows → no skips). The 10 perpetually-"stale" files on
the synthetic corpus are the `.md` member-gen failures (queued defect
— fragment index covers them: 160/160). (Next: profile before
touching — instrument the fixed costs (pool lifecycle, pipeline
construction) rather than guessing; then fresh-ingest cost.)

## 2. Maximum memory footprint (median peak tree RSS)

| Operation | zg 0.2.2 | guidance | Ratio |
|---|---|---|---|
| Fresh index | **568.7 MiB** (embedding model resident) | **36.0 MiB** | guidance **16× leaner** |
| No-op re-index | **365.9 MiB** | **32.7 MiB** | guidance **11× leaner** |
| L0 query | 115.3–129.3 MiB | **25.4–27.5 MiB** | guidance **~5× leaner** |
| Fused query | 413.8–426.8 MiB (model load per invocation) | **29.8–31.3 MiB** | guidance **~14× leaner** |

Index bytes on disk: zg 3.2 MB (vectors + FTS + metadata) vs guidance
1.9 MB total (480 KB JSON + 1.4 MB sqlite, FTS + lemmas, no vectors).

## 3. Output quality (file-level, vs ground truth)

L0 literal queries (F1, F2, S1, S4 — single-file truth; F6a/F6b CJK):

| Query | zg L0 | guidance L0 |
|---|---|---|
| all narrow (6 queries) | hit@5=1, recall=1.0, P@5=1.0 | hit@5=1, recall=1.0, P@5=1.0 |

Broad literal queries (truth larger than output limits):

| Query (truth size) | zg L0 | guidance L0 |
|---|---|---|
| F3 `needle` (7 files) | recall **1.0**, P@5 1.0 (order varies run to run) | recall **1.0**, P@5 1.0, byte-stable (`rg_exhaustive`; iter.4 sort) |
| S2 shared token (160) | recall **1.0** (exhaustive, `rg_exhaustive`) | recall **1.0** (`rg_exhaustive`, byte-stable; iter.2+4) |
| S3 `box` (120) | recall **1.0** (exhaustive) | recall **1.0** (`rg_exhaustive`, byte-stable; iter.2+4) |

L0 empty-literal control (F4 `functions`, F5 `runners` — no file
contains these strings): both tools correctly return zero files. PASS both.

Fused queries:

| Query | zg fused | guidance fused |
|---|---|---|
| F1 / F2 (1-file truth) | target ranked **#1**, +7 vector neighbors (P@5 0.2) | target ranked **#1** (F1 single hit P@5 1.0; F2 +9 lemma/FTS neighbors P@5 0.2) |
| F3 (7) | recall 0.86, P@5 1.0 | recall **1.0**, P@5 1.0 |
| F4 inflection (6) | recall 0.67 (vector route misses 2 svc files) | recall **1.0**, P@5 **1.0** |
| F5 inflection (1) | recall 1.0 (target + 7 neighbors) | recall **1.0**, P@5 **1.0** (single exact hit) |
| F6a / F6b CJK (1) | target #1 + neighbors | single exact hit, P@5 1.0 |
| S1 unique token (1) | target **#1** + 9 neighbors | target **#1** (iter.1 fix) + 9 neighbors, recall **1.0** |
| S4 unique token (1) | target **#1** + 9 neighbors | target **#1** (iter.1 fix) + 9 neighbors, recall 1.0 |
| S2 / S3 broad (160/120) | hit@5=1, limit-capped recall | hit@5=1, limit-capped recall |

All fused file-sets stable across all 5 reps (both tools, every query).

## 4. Findings (ranked by importance)

1. **RESOLVED (iter.1) — guidance lemma route buried exact matches.**
   Was: S1 target absent from top-10 (recall 0.0), S4/F2 targets
   top-5 but not #1. Re-diagnosis moved the fault from FTS to fusion:
   raw FTS ranked `mod_042` #1 (BM25 −4.62 vs −2.5e-06); the
   `--trace` showed FTS rank 1 + lemma-route noise combining in
   rank-only RRF (`fuse_candidates`, K=60) so insertion-ordered lemma
   membership outvoted FTS rank 1. Fix: `fragments_for_lemmas`
   (`src/search-vector/src/db.rs`) now orders by matched-lemma count
   DESC, insertion order (`MIN(rowid)`) on ties — full-query matches
   surface at lemma rank 1. Now: S1 recall 1.0 target #1, S4/F2
   targets #1. Golden: `lemma_lookup_orders_full_matches_before_partial`
   (+ tie-order must-NOT-fire control), `src/search-vector/tests/
   fragments.rs`. No other scoreboard cell moved (all floors held).
2. **RESOLVED (iter.2) — L0 default is now exhaustive (zg parity).**
   Was: line-budgeted early-kill (`hits.len() >= limit`, default 10)
   dropped files nondeterministically under parallel rg (F3 6/7,
   victim varied; S2/S3 hard-capped; explicit `--limit 200` clamped
   to 50 lines by `clamp_limit` on top). Fix: `Commands::Search.limit`
   is now `Option<usize>`; `run_search` resolves per-mode AFTER
   `resolve_mode` — absent limit on L0 means `usize::MAX` (drain the
   sweep, `rg_exhaustive`), absent limit on recall modes keeps 10,
   explicit limits clamp to [1, 50] exactly as before.
   (`src/bin/guidance/src/main.rs`, `src/bin/guidance/src/search.rs`:
   `CLI_DEFAULT_LIMIT`.) Now: F3/S2/S3 recall 1.0 on all 5 reps;
   real-code R2 0.07→1.0, R3 0.44→1.0. Cost (Track C): full drain
   adds ~20 ms on broad queries (S2/S3 29–31 ms vs 12 ms killed;
   real-code 0.09–0.25 s vs 0.04 s) — still 10×+ under zg's
   0.28–0.56 s. Verdict: keep (exhaustive default), bound preserved
   for huge trees via explicit `--limit`. Goldens:
   `rg_absent_limit_returns_every_match_line` (compile-red first) +
   `rg_explicit_limit_still_truncates` control
   (`src/bin/guidance/tests/search_cmd.rs`).
3. **guidance owns the resource axis outright**: 11–16× less peak RAM
   on index, ~14× less per fused query, ~5× less per L0 query. Index
   wall, post-iter.8: FRESH still trails 1.9× on synthetic (4.09 s vs
   2.21 s — first-ingest cost: read + lemmatize + upsert per file, no
   skips possible); WARM re-index leads 1.4× (0.90 s vs 1.28 s).
   Real-code warm sync 1.08→0.90 s (2187-node rewrite now skipped;
   300/300 fragments skipped; R1/R3 probes hold — §7 appendix otherwise
   stands). Remaining index deficit: fresh-ingest cost, then the
   per-invocation fixed costs the strace re-attributed (pool
   lifecycle, pipeline construction — profile before touching).
4. **guidance owns query latency on both routes — with scope labels**:
   L0 by 10–30× is a **runtime/startup win, not an exact-match-logic
   win** (zg's ~300 ms is Node cold-start; both tools wrap the same
   ripgrep family underneath — do not cite it as "better L0 code").
   Fused was ~1.5× **provisional: asymmetric workloads** (guidance
   L1+L2 vs zg L1+L2+L3 with per-invocation model load) — now
   SUPERSEDED by the symmetric round (iter.6): with vectors engaged
   both sides, guidance fused is 0.86–0.89 s vs zg 1.24–1.26 s at
   34 vs 426 MiB. Lighter pipeline, same workload — the provisional
   label is retired for latency (quality was already tied-or-better).
5. **Fused quality is now at parity-or-better on every measured
   query**: guidance leads on inflections against zg's ENGAGED vector
   route (F4 recall 1.0 vs 0.67 with `matchedBy=vector` throughout zg's
   list; F5 P@5 1.0 vs 0.2; real-code R3 0.667 vs 0.333 — §7) and on
   fixture precision (F1/F3/F5/F6 exact-hit P@5 1.0 vs zg's
   neighbor-padded 0.2); unique-token lookups tie at target-#1 on both
   synthetic corpora (S1/S4/F2, post-iter.1), and guidance takes the
   real-code narrow probe outright (R1 recall 1.0 both-truth-top-2 vs
   zg 0.5, truth outside top-5). Fixture CJK and narrow literals are
   ties. Remaining quality gaps: none on the measured set — fused
   broad queries tie (both limit-capped, hit@5=1), L0 is at parity
   (both exhaustive, post-iter.2).
6. **Vector now wired end-to-end (RESOLVED iter.6 — see symmetric
   round below).** Was: provider impls + plumbing existed but the CLI
   passed `embedder=None` on all paths; `--vector` silently answered
   from the lemma route against its own "declines" doc; `models.embed`
   config shape parsed but never read. (The `--trace` "fts" header on
   lemma-only hits is INTENTIONAL zvec-exact vocabulary, pinned by
   `matched_by_provenance_matches_zvec_default` — not changed.)
   Track C cost review (iter.7 ablation, `vec.jsonl`, same DB,
   embedder on vs off): fused quality Δ is ZERO cells on the measured
   (literal-heavy) set — hit@5/recall identical on all 4 queries, only
   tail order shifts. Query-time vector cost when configured: +15–50 ms
   / +~3 MiB per fused query (one HTTP query-embed). Sync-time vector
   cost: +5.8 s per 160 files fresh (~36 ms/file; warm gated to zero
   by the iter.7 ingest gate). Verdict: KEEP the wiring — the gate it
   needed already exists by construction (no backend → vector leg
   absent; `fuse-novec` is today's default path, zero behavior change
   for unconfigured users), and the measured set cannot discriminate
   semantic queries, which are L3's stated motivation (finding 1 cuts
   against FTS-only retrieval — observed L3 motivation, not a claim).
   The actionable vector cost was the ungated re-embed, repaired this
   iteration. Standing debt (unchanged): no persistent embedding cache
   (`embedding_cache` table created, never read — the per-process
   `CachedEmbeddingProvider` is the only cache, so every cold process
   re-embeds; the ingest gate now bounds this to changed files).
7. **Design choices: where the tools are the same, where they differ
   (Track C synthesis, iter.8 — nothing here is new code, every cell
   cites a record or a trace).** SAME: (a) L0 wraps the same ripgrep
   family — the 10–30× gap is Node cold-start vs compiled, labeled a
   startup win since iter.1; (b) fusion is rank-only RRF with the
   SAME tested constant K=60 (ported, not tuned — Gate −1 reuse).
   DIFFER, with per-choice verdicts: (c) morphology — guidance's L2
   rule-lemma route (always attached in `run_recall`, even under
   `--fts`) vs zg's vector neighbors. Engagement proof: `--fts --trace`
   on `functions` shows NO fts-route line (literal FTS finds nothing)
   with `lemma rank 1 found true` carrying the full 1.0 recall, while
   `scale_needle_042` shows both routes at rank 1. Quality: guidance
   F4 1.0 vs zg-fused 0.67, F5 P@5 1.0 vs 0.2 — the lemma route alone
   beats zg's engaged vector route on inflections, at zero embedding
   cost (index-time rows + one GROUP BY query). Verdict: KEEP and
   protect — this is the distinguishing quality feature. (d) vector
   recall — zg HNSW/FP32 with per-invocation model residency (426 MiB,
   1.25 s) vs guidance q8 brute-force + one HTTP query-embed
   (34 MiB, 0.86 s). Quality ties on the measured set (iter.6–8
   symmetric rounds + ablation: zero cells move). Verdict: KEEP both
   costs where they are — guidance's vector bill is ~30 ms/query and
   only when configured; zg's residency is its architecture (§5
   ceiling, not our target). (e) index pipeline — zg single
   scan+extract+embed (fresh 2.2 s, model resident) vs guidance
   two-step (member JSONs → node-sync + fragment ingest; fresh 4.1 s,
   36 MiB). The two-step's query contribution on measured paths is
   ZERO by construction (no query path reads `guidance_nodes` — only
   MCP status and tests do; recall reads `zg_*` built from sources,
   not from member JSONs), so its cost had to fall to ~zero when idle
   instead: done (iter.7 fragment gate + iter.8 node-sync gate; warm
   4.03→0.85 s synthetic, 175.8→0.90 s real). Verdict: KEEP the
   architecture (it serves MCP/synthesis/incremental consumers zg has
   no equivalent of — `gen_if_stale`, watch mode), GATED (done).
   Net: guidance's distinguishing features (L2 lemmas, two-step
   incremental index, q8 vectors) are now all on the right side of
   their cost/quality lines; the remaining deficit (fresh ingest,
   per-invocation fixed costs) is shared-machinery speed, not
   architecture.

## 6. Iteration log

- **Iter.1 (Track A — repair).** Target: S1 fused recall 0.0.
  Mechanism: `GuidanceDb::fragments_for_lemmas`
  (`src/search-vector/src/db.rs:791`) — `DISTINCT … ORDER BY rowid`
  made the lemma route non-discriminative; rank-only RRF in
  `fuse_candidates` (`src/guidance/src/query/fusion.rs:62`, K=60)
  let it outvote FTS rank 1 (delta rank1→rank2 is 0.00026 vs ~0.01
  noise contribution). Change: `GROUP BY fragment_id ORDER BY
  COUNT(*) DESC, MIN(rowid) ASC` (one SQL line + doc comment; no
  signature/API change; `idx_lemmas_lemma` keeps it index-assisted).
  Goldens first (red confirmed): full-match-first + tie-order
  control. Result: S1 0.0→1.0 (#1), S4/F2 → #1, all other cells
  held, `cargo test -p search-vector` 31 green. Cost review: the
  lemma route's marginal contribution is now positive on 3 queries
  (S1/S4/F2 rank gains) with zero measured latency/RSS delta —
  verdict: keep (this iteration doubles as its Track C evidence).
- **Next actionable:** instrument-then-cut the per-invocation fixed
  costs (pool lifecycle, `NlpPipeline::en_default`, double open —
  profile before touching), then FRESH ingest cost (1.9×). Warm
  write-paths are closed (fragment gate iter.7, node-sync gate
  iter.8).
- **Iter.2 (Track A — repair + Track C cost verdict).** Target: finding 2
  (L0 broad-query recall: F3 0.86, S2 0.06, S3 0.04).
  Mechanism: `RgBackend::search_with_options`
  (`src/guidance/src/query/rg_backend.rs:172`) — `hits.len() >= limit`
  counts MATCH LINES under parallel-rg order (nondeterministic file
  victims); CLI `--limit` default 10 shared across modes; explicit
  `--limit 200` additionally clamped to 50 by `clamp_limit`. Change:
  `Commands::Search.limit: Option<usize>`; per-mode default resolved
  in `run_search` after `resolve_mode` (Rg+absent → `usize::MAX`
  drain; recall+absent → `CLI_DEFAULT_LIMIT`=10; explicit → clamp).
  Goldens first (compile-red confirmed — the `Option` contract did not
  exist): exhaustive-default + explicit-truncation control; 4 existing
  callers updated `Some(..)`. Result: F3/S2/S3 1.0 on all 5 reps,
  real-code R2/R3 → 1.0, all other cells held, explicit `--limit 5`
  verified truncating end-to-end. Cost review: exhaustive L0 adds
  ~20 ms broad-query (still 10×+ under zg) — verdict: keep default,
  bound via explicit limit. MCP tool path untouched (own default 10).
- **Iter.3 (Track A — repair + Track C cost verdict).** Target: finding 3
  (index wall: 7×/13× synthetic, ~31× real).
  Profiling (strace + scaling + timing probe, no product change):
  warm `index` burned 6 s user CPU with ~zero syscalls and "0 generated";
  100-file fresh and warm runs cost IDENTICALLY (3.7 s) → cost outside
  generation; 100 `.txt` files (never parsed) cost the same → cost in
  `select_files`. Probe: `matches_default_file_pattern` = 3.89 s/100
  files — 24 fresh `regex::Regex` compiles per file (~39 ms/file debug).
  Fix: `DEFAULT_IGNORED_MATCHERS: OnceLock<Vec<Regex>>` in
  `src/guidance/src/selection.rs` + `pub(crate) compile_path_glob` in
  `src/guidance/src/query/glob.rs`; identical match semantics (all
  defaults carry globs → always took the regex branch). Goldens first
  (compile-red: cache probe missing; then a wrong expectation on
  `*.png` corrected against the existing suite): multi-pattern
  equivalence + cache-populated assertion + per-call-glob control.
  Result: warm-100-files 3.73 s → 0.05 s (70×); fresh 3.78 s → 0.09 s;
  bench fresh total 16.8 s → 4.1 s (1.8× of zg), re-index 17.2 s →
  4.2 s (3.3×); real-code `index` 13.4 s → 2.0 s. All quality cells
  held. Cost review: the recompilation contributed zero quality
  (identical patterns) — pure waste, verdict: delete (replaced by
  compile-once). Remainder (sync 4.1 s synthetic / 175.8 s real) is
  ungated fragment-ingest + node-sync → later iteration (`dag`
  mtime tracking).
- **Iter.4 (Track A — repair; query-response reliability).** Target:
  L0 byte-output nondeterminism (F3/S2/S3 `stable=False` — sets
  complete since iter.2, order varied).
  Mechanism: `RgBackend::search_with_options`
  (`src/guidance/src/query/rg_backend.rs`) pushed NDJSON matches in
  parallel-rg arrival order with no sort; render printed vec order.
  Sole production consumer is the CLI (MCP has its own path).
  Change: `sort_rg_hits` — stable `(path, line, column)` sort after
  the context flush, before the mtime filter; explicit-limit kill
  still fires on arrival count (only the surviving subset is ordered).
  Goldens first (compile-red: sorter missing): shuffled-order +
  context-glued assertion; explicit-limit bound control (passes
  before+after). Result: F3/S2/S3 guide-L0 `stable=False→True`
  (byte-identical reps incl. real code; zg still `False`), all other
  cells held, L0 medians unchanged (sort is noise). Cost review:
  O(n log n) on hits, unmeasurable — verdict: keep.
- **Iter.5 (Track A — repair; index hygiene / apples-to-apples).**
  Target: guidance indexed its own `.guidance.db-wal` as a fragment
  (161 vs 160 files on scale; 18 vs 17 on fixture) — only hidden DIRS
  were skipped, never hidden files (rg/zg skip both by default).
  Change: dotfile skip in `select_walk_entry`
  (`src/guidance/src/selection.rs`, explicit `include_globs` still
  restores — the raster precedent). Goldens first (red: hidden file
  selected today) + explicit-restore control. Result: 160/160 and
  300/300 fragments, zero artifacts on all corpora; every quality
  cell re-verified (systematic scan: ZERO cells where zg beats
  guidance on recall or hit@5; two where guidance beats zg — F3/F4
  fused; real code: guidance leads all three fused probes, ties L0).
  zg side verified clean (exactly 160 files indexed, "160 added").

- **Iter.6 (Track A — repair + L3 wiring; symmetric benchmark).**
  Target: finding 6 (vector unwired; `--vector` silent fallback).
  Gaps: factory rejected `"llama:"` (UnknownProvider); the default
  config's `"embed": {dims, cache_limit}` object was written but never
  parsed (round-trip bug); the binary never built a provider
  (`embedder=None` on all paths). Changes: `llama:` arm in
  `create_embedding_provider` (`src/llm/src/embeddings.rs`,
  OpenAI-compatible, key defaults to `local`); `EmbedConfig` +
  `embed` field (`src/guidance/src/config.rs`, object wins over flat
  legacy fields; dims unknown → decline, no magic defaults);
  `embed::embedder_from_config` (`src/bin/guidance/src/embed.rs`,
  offline construction); wired into `run_search` (query leg) and
  `ingest_workspace_fragments` (fragment leg); `--vector` without a
  backend is now a named error. Goldens first (llama-constructs
  offline red via UnknownProvider; config-object red via missing
  field; decline red behaviorally; builder-None red via missing
  module) + live-ai round-trip (`live/embed_live.rs`, loopback,
  skip-not-fail; also fixed pre-existing `p4b_live.rs` by-ref rot).
  Symmetric round (`vec.jsonl`, bench-vec = scale + llama config,
  160/160 q8 vectors, zg freshly indexed with vectors): narrow
  queries tie at target-#1 both sides (S1, S4, recall 1.0); broad
  queries tie limit-capped (hit@5=1 both); `guide-vector` route
  matches `guide-fuse` throughout. Fused latency WITH vectors both
  sides: zg 1.24–1.26 s / 426 MiB vs guidance 0.86–0.89 s / 34 MiB —
  the asymmetry excuse is retired for latency. Index with vectors:
  zg 2.26 s vs guidance 7.14 s (0.10 + 7.04; embeds ≈ 19 ms/file).
  Cost review: per-invocation provider rebuild is offline-cheap;
  per-file HTTP embeds are the sync cost (no persistent cache — the
  `embedding_cache` table is created but never read; logged debt).
  Observed alongside (pre-existing, queued): member-doc generation
  fails for ALL `.md` files (`AstParser`: "unsupported language") —
  fragment index unaffected (160/160).

- **Iter.7 (Track A — repair: change-gated fragment ingest + Track C
  vector cost verdict).** Target: finding 3 remainder — warm `sync`
  cost 4.03 s ≈ fresh 4.01 s with zero changes (member-gen already
  gated: `--no-db` warm sync proves status+gen-skip costs 0.010 s, so
  the ~4 s is node-sync + fragment ingest). Mechanism:
  `ingest_workspace_fragments`
  (`src/bin/guidance/src/index_cmd.rs:83`) re-ran read + NLP
  lemmatize + optional HTTP embed + transactional upsert per file with
  no change detection — while `zg_files` already stores the
  fingerprint (`size_bytes`, `last_modified_time`) on every upsert.
  Change: `GuidanceDb::fragment_freshness`
  (`src/search-vector/src/db.rs`, one indexed-PK row read incl. an
  `EXISTS` embedding probe) + skip gate before the file read; probe
  failure fails OPEN (ingest as today — never lose content); a
  configured embedder still re-ingests unembedded rows (backfill);
  `FragmentIngestStats.skipped_unchanged` reported in-band ("160
  unchanged skipped"). Goldens first (compile-red): freshness-none /
  fingerprint-match / embedded-flag (`search-vector/tests/
  fragments.rs`) + second-pass-skip with FTS-intact assertion and two
  must-NOT-fire controls (modified file, same-size+moved-mtime —
  both re-ingest; the sleep mirrors the house staleness tests).
  Test-setup finding (pre-existing, queued, NOT this change): the db's
  own `-shm`/`-wal` sidecars are selection candidates when the db
  filename has no leading dot inside the roots — production is
  protected by the iter.5 dotfile rule (verified: zero db-ish rows in
  160 bench-scale files); second-pass goldens isolate db from roots.
  Result: warm sync 4.03→0.87 s synthetic (4.6×; "Ingested 0 files,
  160 unchanged skipped"), 9.30→0.90 s vector-configured (10×),
  175.8→1.08 s real-code (163×, 300/300 skipped, R1/R3 probes hold);
  one-edit sync ingests exactly 1 file ("159 unchanged skipped").
  Fresh ingest unchanged (4.08 s — no rows, no skips). Residual:
  selection walk + member-gen status + UNGATED node-sync
  (`sync_from_dir` wipe+rewrite — next iteration) + 160 PK probes.
  Track C vector verdict: see finding 6 (keep, gated by construction;
  quality Δ zero cells; query +15–50 ms / +3 MiB configured-only;
  sync +36 ms/file fresh, zero warm).
  Cost review: 160 PK probes add unmeasurable time (warm-sync
  min=max=0.871 s across reps); the skipped work (NLP + upserts, and
  HTTP embeds when configured) contributed zero quality on unchanged
  files — verdict: keep gate, next target the node-sync rebuild.

- **Iter.8 (Track A — repair: node-sync watermark gate + Track C
  design-choice synthesis).** Target: the warm-sync residual
  (node-sync "Synced 121/2187 nodes" every run). Mechanism:
  `GuidanceDb::sync_from_dir`
  (`src/search-vector/src/db.rs:470`) — unconditional DELETE +
  full member re-insert + per-member dup-check SELECTs. Change:
  `sync_state` watermark table (additive migration, same precedent as
  the file-status columns) + `(max JSON mtime, file count)`
  fingerprint (`NodeSyncFingerprint`); skip the rebuild iff count > 0
  and the mark matches (`Ok(0)` — "Synced 0 nodes", same disclosure
  discipline as member-gen's "0 generated"). Count-zero always runs
  (emptied doc dir still clears — pinned, not assumed); corrupt marks
  fail open toward rebuild; the mark advances only on success (crash
  anywhere → next sync rebuilds → rows converge). Goldens first (new
  `search-vector/tests/node_sync.rs` + forwarder, per convention):
  second-sync-skips (RED pre-change) + three must-NOT-fire controls
  (modified doc via future-mtime touch — no sleep; deleted doc
  converges with nodes gone; empty dir clears). Result: "Synced 0
  nodes" warm on both corpora; wall −11 ms synthetic / −183 ms real
  (1.083→0.900 s) — small, honestly reported: the strace
  re-attribution (88% of syscall time in `futex`, 0.41 s/217 calls)
  shows the residual is per-invocation fixed costs (Tokio + AST/DB
  pool build/teardown, `NlpPipeline::en_default`, two opens), scaling
  weakly with corpus size. The gate's real value is skipped write
  churn (121/2187-node WAL rewrites) + closing the last ungated write
  path. All quality cells held (full A/B/C + vec + ablation
  re-metered: zero guide regressions; vec warm sync 0.844 s, fresh
  embeds 10.075 s, 160/160 q8, 121 nodes). Track C synthesis: finding
  7 (same/differ per design choice with engagement evidence).
  Cost review: one watermark read + one doc-dir walk per sync (~ms);
  verdict: keep. Next target: instrument-then-cut the fixed
  per-invocation costs (pool lifecycle, pipeline construction), then
  fresh-ingest cost — profile before touching either.
## 5. Threats to validity

- The main corpus runs guidance L3-absent by setup (no embedding
  backend); the vector-enabled symmetric round lives in `vec.jsonl`
  (both sides vectorized, engagement proven per record:
  `matchedBy=fts+vector` / `recall vector route … found true`), with
  the on-vs-off ablation in the same file. Verdicts that cite a
  guidance vector route name that file; verdicts from `results.jsonl`
  are FTS+lemma and say so.
- zg server mode tested, not assumed: `zg server on` + `ZVEC_GREP_MODE=
  server` CLI queries on the fixture show NO latency win (L0 0.315 s,
  fused 1.43 s — server is an MCP surface, not a query hot path; the
  daemon's work isn't in the client tree, wall time still counts it).
  The cold-start gap is therefore structural to CLI-vs-CLI comparison,
  and the L0 verdict stays labeled a startup win (§7).
- Quality parsing is file-level from rendered stdout, not
  rank-correlation over full lists; P@5 punishes zg's neighbor-padding
  by design choice of metric.
- Scale corpus is adversarially uniform (designed to stress
  discrimination); real codebases have more lexical entropy, which
  flatters BM25. The §7 real-code round is the counterweight.
- 2 ms RSS polling can miss sub-millisecond allocator spikes; peak
  figures are lower bounds. Relative ratios are robust to this.
- Sample depth: 5 reps (synthetic) / 3 reps (real-code), medians with
  min/max throughout. No daemon hot-path exists on the guidance side
  (MCP stdio only, no resident query server) — both sides are measured
  cold, which is the honest symmetric choice available.

## 7. Appendix: real-code subset round + server probe (`real.jsonl`)

`/tmp/bench-real`: 300 `.rs` files (2.8 MB) copied from this monorepo's
`src/` (alphabetical head: bin, common-core, concept, content-node,
coral, dag, db, fluent-*, guidance-partial). Indexed by both tools;
queries ×3 reps per tool per route; ground truth via
`rg -l --fixed-strings`; fused file-sets stable across all 3 reps
(both tools, all queries) except guide L0 `candidate` (set varies —
early-kill nondeterminism, reproduces finding 2 on real code).

| Probe | zg | guidance |
|---|---|---|
| Index wall / peak RSS | **1.5 s** / 369.3 MiB (reruns; first run 6.4 s / 843.3 MiB — cold-model effect, both recorded) | 176.0 s (2.0 index + **174.0 sync**) / 62.2 MiB |
| R1 narrow `thread_local_resource` (truth 2): L0 | recall 1.0 | recall 1.0 |
| R1 fused | recall 0.5, truth outside top-5 (vector neighbors bury exact hits) | recall **1.0**, both truth files top-2 |
| R2 broad `candidate` (truth 28): L0 | recall **1.0** (exhaustive) | recall **1.0** (`rg_exhaustive`, iter.2; 0.24 s wall) |
| R2 fused (limit 10) | hit@5=1, recall 0.14 (4 files) | hit@5=1, recall **0.36** (10 files) |
| R3 inflection `fragments`→`fragment` (truth 15): L0 | recall **1.0** (literal, 9/9) | recall **1.0** (literal 9/9, iter.2; 0.09 s wall) |
| R3 fused | recall 0.33 | recall **0.67** |
| Query latency L0 / fused | 0.30–0.56 s / 1.31–1.35 s | **0.012–0.053 s** / **0.80–0.85 s** |
| Query peak RSS L0 / fused | 115.8–138.1 MiB / 447.1–453.0 MiB | **24.6–27.4 MiB** / **30.8–32.5 MiB** |

Read: every synthetic-corpus pattern reproduces on real code — plus
two sharpened points: (a) zg's vector route buries exact matches on
real code too (R1 hit@5=0), where guidance's lemma+FTS fusion now
takes both top slots; (b) post-iter.3, member-doc `index` fell
13.4 s → 2.0 s (parse work is real: ~36 ms per 33 KB file), leaving
the ~176 s `sync` step (ungated fragment-ingest + node-sync) as the
concrete Track C / next-iteration target — the `dag` mtime-tracking direction.

Server probe (`server_probe.jsonl`, fixture corpus): `zg server on`,
`ZVEC_GREP_MODE=server` — L0 0.315 s / 123.2 MiB client-tree, fused
1.430 s / 164.7 MiB client-tree (daemon-side work excluded from RSS
but included in wall). Verdict: no CLI acceleration; the daemon is an
MCP surface. Server stopped afterwards (clean state).

Harness postmortem: 6 fused records on real code (the largest
stdouts, ~300 KB full-Prose) deadlocked the old `measure.py`
(64 KiB pipe buffer + `poll()` spin). Fixed with a drain thread;
those records were re-run (wall ~0.8 s, confirming no guidance
performance anomaly — the "hang" was measurement, not product).
`results.jsonl` records all completed pre-fix and are unaffected.

## 8. What this round did NOT claim

- The L0 latency gap is a startup/runtime gap, not an exact-match-logic
  gap (both sides wrap the same ripgrep family).
- The fused latency gap compared asymmetric workloads (guidance L1+L2
  vs zg L1+L2+L3) until iter.6; the symmetric round (vectors both
  sides) retired the provisional label for latency. Quality verdicts
  from the asymmetric rounds stand — all were re-verified with zg's
  vectors engaged, and the symmetric round ties them.
- Index-bytes totals compare vector-carrying zg against vector-less
  guidance; the byte claim rests on per-vector q8 evidence only.
- The zg CLI path quirk (`--rg` with an explicit path prints "No
  matches"; pathless works) is a compatibility note on the tool under
  test, not a guidance verdict input.
- Real-code coverage is a 300-file bounded subset, not the full
  monorepo — Gate 0's frozen-corpora requirement is exercised, not
  exhausted.
- CLI `--rg` without `--limit` now drains the sweep; the MCP search
  tool keeps its own default limit (10, clamped to 50). The two
  surfaces intentionally differ — MCP callers pass explicit bounds.
- No guidance vector route was exercised anywhere in this report
  before iter.6: earlier "guidance fused" cells are FTS+lemma — now
  joined by the vector-enabled round (`vec.jsonl`, both sides
  vectorized). `--vector` without a backend is now a named decline;
  the `--trace` "fts" header on lemma-only hits is intentional
  zvec-exact vocabulary (pinned test), with route participation in
  the recall lines.
- The iter.7 ingest gate is size+mtime change detection, not content
  addressing: a content swap preserving both (`cp -p` of different
  bytes) reads as fresh; same-size edits with a moved mtime still
  re-ingest (pinned). The freshness probe fails open (ingest as
  before), so a broken probe costs time, never content.
- Node-sync (`sync_from_dir` DELETE + full rewrite) is still ungated —
  the warm-sync residual; its gating is the queued next iteration,
  not part of the iter.7 win.
- `vec.jsonl` contains two `V-guide-sync-fresh` records: 0.871 s (a
  gated run on pre-existing state, mislabeled before the corpus wipe)
  and 9.821 s (the true fresh-with-embeds number after the wipe). No
  table cites their mixed median; the cited values are 9.821 fresh /
  0.90 warm.
- §7 (real-code appendix) was not re-run as a matrix this iteration;
  the real-code claims rest on the bounded iter.7 probes (gated warm
  sync 1.077 s, 300/300 skipped, R1/R3 fused probes hold) plus the
  standing appendix.
- The node-sync gate is (max-mtime, file-count) change detection: a
  delete+add pair keeping the count with an older-or-equal max mtime
  reads as fresh (documented, same risk class as all mtime discipline
  here). "Synced 0 nodes" means zero writes, not zero checking — the
  doc-dir walk + watermark read still run (~ms).
- `--fts` is FTS **plus the always-attached lemma route** (fused via
  RRF), not FTS-only: there is no lemma-less recall mode. The F4
  `--trace` ("fts rank 1" header with only a lemma recall line) is the
  known `derive_matched_by` vocabulary (lemma-only → "fts" label),
  route participation is in the recall lines.

## 9. Appendix: explain-quality baseline (2026-09-11; no product change)

Golden set (`explain_golden.jsonl`): 14 hand-verified NL→context queries
+ 3 out-of-corpus controls. Fixture: EF1–EF4 narrow ("where is X
defined": findNeedle1→web/svc_1.ts, validate_total_3→src/mod_3.rs,
SearchService2→web/svc_2.ts, run_stage_5→src/mod_5.rs), EF5–EF7 broad
("how does searching for needles work"→overview+6 svc; "how does the
pipeline validate running totals"→8 rs+overview; "which modules run the
pipeline stages"→8 rs), EF8 CJK narrow (検索→docs/cjk_ja.txt). Scale:
ES1–ES2 narrow (scale_needle_042→src/mod_042.rs,
tsNeedle_17→web/svc_17.ts), ES3–ES5 broad (scale_shared_token→all 160
files; box widgets→120 rs; notes carrying the shared token→10 md), ES6
narrow (mdmarker_00→docs/note_00.md). Truth sets grep-verified against
the corpora. Controls EC1–EC3 (quantum entanglement / zxqy nonexistent
token / photosynthesis) must return empty. Runner
(`run_explain_bench.py`): fresh index+sync of both corpora on the
current binary, then `explain` + `search --fuse --limit 10` per query ×3
reps via `measure.py` → `explain_results.jsonl`; scoring
(`analyze_explain.py`) is basename file-set diff in the style of
`analyze.py` (relevant-set recall + hit@5 + P@5; limit 10 caps broad
recall by construction — stated, not tuned).

Floors (`explain` as-is; `fuse` = same NL query on the fused path):

| Query | explain recall/hit@5/P@5 | fuse recall/hit@5/P@5 |
|---|---|---|
| EF1 findNeedle1 (ts truth) | 0.000 / 0 / 0.000 | 1.000 / 1 / 1.000 |
| EF2 validate_total_3 (rs) | 1.000 / 1 / 1.000 | 1.000 / 1 / 0.200 |
| EF3 SearchService2 (ts) | 0.000 / 0 / 0.000 | 1.000 / 1 / 0.200 |
| EF4 run_stage_5 (rs) | 1.000 / 1 / 1.000 | 1.000 / 1 / 0.200 |
| EF5 needles broad (md+ts) | 0.000 / 0 / 0.000 | 1.000 / 1 / 1.000 |
| EF6 totals broad (rs+md) | 0.889 / 1 / 1.000 | 1.000 / 1 / 1.000 |
| EF7 stages broad (rs) | 1.000 / 1 / 1.000 | 1.000 / 1 / 0.800 |
| EF8 CJK (txt) | 0.000 / 0 / 0.000 | 1.000 / 1 / 1.000 |
| ES1 scale_needle_042 (rs) | 1.000 / 1 / 1.000 | 1.000 / 1 / 0.200 |
| ES2 tsNeedle_17 (ts) | 0.000 / 0 / 0.000 | 1.000 / 1 / 0.200 |
| ES3 shared-token (160) | 0.062 / 1 / 1.000 | 0.062 / 1 / 1.000 |
| ES4 box (120) | 0.042 / 1 / 1.000 | 0.083 / 1 / 1.000 |
| ES5 notes (10 md) | 0.000 / 0 / 0.000 | 1.000 / 1 / 1.000 |
| ES6 mdmarker_00 (md) | 0.000 / 0 / 0.000 | 1.000 / 1 / 0.200 |
| EC1–EC3 controls | empty (PASS) both paths | empty (PASS) both paths |

Mean recall on the 14 non-control queries: explain 0.357, fuse 0.868
(gap +0.511). All explain outputs byte-stable across reps. Explain wall
7–14 ms vs fuse ~0.8 s (different workloads — stated, not a verdict).

Structural cause (verified post-fresh-index, not inferred):
`guidance_nodes` holds ONLY `.rs` rows (16 fixture / 121 scale; zero
ts/md/txt) and `.guidance/src/` holds only `src/*.rs.json`, while
`zg_fragments` holds the full corpora (17 / 160). Every explain miss is
a query whose truth lives outside `.rs` — unfixable on the current
path by tuning. Rs-only queries already score 0.889–1.0.

Verdict: PORT. `explain` moves onto fused recall; the closure-expansion
work builds on the ported path. The port is a declared behavior change
(table content/ordering will change; output shape stays) with compat
analysis required before it lands. No scoreboard cell above is
re-pinned: no product behavior changed in this round.

## 10. Appendix: explain-path re-pin (2026-09-11; behavior changed)

`explain` now runs fused recall (same assembly as `search --fuse`) plus
an additive `### Context` section (depth-1 dependents + dependencies of
the top-3 fused files, provenance lines, budget 12). The hits table
keeps its shape; the legacy `hybrid_search` + member-JSON substring
legs are deleted (M1 PORT verdict is the separately-recorded
justification for the table-content replace; the expansion itself is
purely additive — table bytes identical with/without it, pinned by
test). Scores are fused RRF magnitudes + unscored context lines (M5
owns magnitude reading).

Re-meter of the §9 golden set (same runner, same 17 queries ×3,
pinned budget 12): explain mean recall **0.357 → 0.868**, gap to fused
search **+0.511 → +0.000** (every cell now equals the fused cell;
controls still empty 6/6; all outputs byte-stable). Table:

| Query | explain before | explain after (= fuse) |
|---|---|---|
| EF1 findNeedle1 / EF3 SearchService2 / EF5 needles / EF8 CJK | 0.000 | 1.000 |
| EF2 / EF4 / EF7 (rs narrow/broad) | 1.000 | 1.000 |
| EF6 totals broad | 0.889 | 1.000 |
| ES1 / ES2 / ES5 / ES6 | 1.000 / 0.000 / 0.000 / 0.000 | 1.000 |
| ES3 shared-token (160 truth, limit 10) | 0.062 | 0.062 |
| ES4 box (120 truth, limit 10) | 0.042 | 0.083 |
| EC1–EC3 controls | empty | empty |

Context calibration (connected 15-file fixture: 12-spoke hub + 2
seeded distractors; queries CQ1–CQ3 with hand-verified truth):
budget sweep (depth-1, table-deduped) marginal-gain totals —
uncapped +0.923, cap-12 +0.923, cap-10 +0.769, cap-8 +0.615, cap-5
+0.385, cap-3 +0.231. Pinned budget: **12** (smallest cap at full
marginal gain; CQ1 table 0.077 → table+context 1.000). Seeded
distractors never enter context at any cap (structural exclusion,
asserted). Recorded precision cost: hub-dependency noise on narrow
queries (CQ2/CQ3 context precision 0 — bounded by the budget, not
tuned away). Held-out half of the §9 set (EF2, EF4, EF6, EF8, ES2,
ES4, ES6 — no tuning touched it): table parity held everywhere, zero
context lines on the edgeless corpora (no flooding where no edges
exist). Cost: explain wall 7–14 ms → ~0.8 s (the fused workload);
no search cell moves (search assembly untouched).

## 11. Appendix: RRF-magnitude decision (2026-09-11; no fusion change)

Standing warning replaced with a proven statement. Characterization
(X=[Fts#1] 1/61 ≈ 0.0164 vs Y=[Lemma#5, Vector#5] 2/65 ≈ 0.0308,
diffuse fuses first) landed red and stands as a green boundary pin
(`rank_only_rrf_boundary_two_mid_ranks_outvote_one_top_rank`,
exact-arithmetic assertions). Decision: **keep rank-only RRF** —
(a) over (b) magnitude-aware and (c) precise-hit guard, both spiked
and measured on the full paired matrix: (c) zero movement on all 11
queries (the S1-shaped case never occurs in the matrix — shipping
the rule would price unmeasured risk for zero measured return);
(b) recall-neutral with rank-1 flips inside truth sets, model
unsound (lemma-route scores are constant 1.0; FTS scores unbounded
−BM25), and breaks an existing golden. Blast-radius evidence and
spike code (fully reverted — `fusion.rs` byte-identical) in
`M5_NOTES.md`; baseline `results.m5base.jsonl` (full A/B/C re-run:
fresh 4.10 s, warm 0.85 s, every fused cell identical to the pins
above). Stance: RRF sums are ordinal-composite, not confidence;
precise-hit-wins is not guaranteed at 3 routes. Vec leg not
re-runnable here (no embedding backend — `vec.jsonl` cited, not
re-verified; the options touch fusion ordering only, so the gap
carries no decision risk). No quality cell re-pinned: nothing moved.
Any future scoring route (L4 especially) re-opens this entry.
