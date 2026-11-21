# Polish P6b log — lazy lemma pipeline (shipped)

Date: 2026-09-11. Profile input: the P6a record (per-invocation ~810 ms
is `NlpPipeline::en_default()` construction; recall/DB/pools are noise
beside it).

## What changed (4 call sites, constructor untouched)

- New `LazyNlp` holder in `query/ingest.rs` (home of the constructor
  and `query_lemmas`): `OnceLock`-backed, builds at most once via the
  stock constructor (`get`) or an injectable factory (`get_with`,
  tests count builds). Absence is cached too — no rebuild storm on
  the failure path. Need is task correctness (a lemma route will run,
  a file will ingest), never a confidence judgment.
- `search` Fuse assembly, single-route assembly, and MCP explain now
  enter recall through the holder (one construction per invocation,
  at point of use — identical objects, identical counts, identical
  walls on recall paths, by design).
- `ingest_workspace_fragments` builds on the first file that actually
  ingests instead of unconditionally: fully-skipped syncs never pay
  construction. The `--rg` path is structurally pipeline-free (no
  holder, no parameter — there is nothing to gate).

## Tests (red-first at the boundary, green)

- `lemma_need_constructs_exactly_once` (counting factory, repeated
  need → 1 build), `failed_construction_is_cached_not_rebuilt`,
  `untouched_holder_builds_nothing` (`tests/query_ingest.rs` via the
  `#[path]` forwarder, per convention).

## Walls (measure.py cold-process, medians)

- Warm sync (0 changed, 160 skipped): 0.859 s → 0.073 s (11.8×,
  clears the 0.4 s target; peak RSS 33.0 → 27.3 MiB).
- `search --rg`: 0.012 s → 0.012 s (never paid, still never pays).
- `search --fuse`: ~0.81 s → ~0.81 s (minima coincide: 0.804 post vs
  0.807 pre; medians differ by machine noise under elevated load).
  INVARIANCE, not a miss: the lemma route participates in every
  recall (derived inside `build_recall_routes`, not plan-gated), so
  the pipeline is required work on recall paths — skipping it would
  move F4/F5-style inflection recall. The milestone gate's fused-wall
  clause cannot be met by any lazy boundary without breaking the
  byte-identical-quality clause; the profile proves the 810 ms is
  required, so this step records the invariance instead of
  manufacturing movement.

## Quality matrix (fresh index+sync both corpora, current binary)

- Fused (m5 runner, 11 queries × 5 vs `results.m5base.jsonl`):
  truth-recall 11/11 and rank-1 11/11 identical, 5-rep stability
  11/11, full file-sets identical 9/11. F4/F5 inflection queries hold
  at recall 1.0 — the pipeline provably runs in both fresh ingest
  and query (fallback-only could not recall them).
- Two tail-only drifts, both non-truth: F2 drops tail mention
  `overview.md`; S1's tied tail reads mod_000–007 instead of
  mod_111–119 (rank-1 `mod_042.rs` and recall 1.0 intact). Cause:
  index rebuild history, not this diff — and refined twice since.
  CORRECTION (same session): an external process bulk-wrote 128
  foreign member sidecars into both fixtures' source trees at
  02:07:06–07 (identical timestamps, content differs from product
  sidecars; /tmp/p6ab untouched by me at that hour — definitive).
  The 02:07 strays were ingested by one intermediate rebuild
  (explaining its tails AND a 160→280 skip-count jump); removed,
  fixtures verified canonical (160 + 17 sources). On clean rebuilds
  S1 reproduces the m5base tail ORDERED-IDENTICAL and F2 too —
  so tied tails follow rowid history and rebuilds may permute them,
  while scores/rank-1/recall never move. This diff is content-neutral
  by construction (same constructor, same arguments, same single
  call on recall paths — it cannot alter scores, rows, or order).
- rg (11 queries × 5, current CLI shape): file-sets identical 11/11.
  (First attempt compared against the retired `query` subcommand
  argv and empty-matched; re-ran correctly — harness bug, not product.)
