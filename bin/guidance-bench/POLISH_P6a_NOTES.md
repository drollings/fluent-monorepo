# Polish P6a log — per-invocation cost attribution (no code)

Date: 2026-09-11. Corpus: `/tmp/bench-scale` (120 files indexed, 130
walked; 10 known-stale `.md` member-gen failures — the standing
baseline). Binary: current tree. Method: `measure.py` cold-process
wall + peak RSS (3 reps each) plus `strace -c` syscall totals. No
source changes in this step.

## Wall times (median of 3)

| Invocation | Wall | Peak RSS |
|---|---|---|
| warm sync (0 changed, 160 skipped) | 0.859 s (0.852–0.871) | 33.0 MiB |
| `search --fuse` | 0.812 s (0.808–0.824) | 30.3 MiB |
| `explain` | 0.814 s (0.811–0.816) | 30.0 MiB |
| `search --fts` | 0.818 s (0.818–0.829) | 30.9 MiB |
| `search --rg` | 0.012 s (0.010–0.013) | 27.8 MiB |
| `search --vector` (declines, no backend) | 0.005 s | 8.9 MiB |

Warm sync matches the M3 0.85 s residual exactly — flat across the
intervening series (no per-invocation cost added since).

## Attribution (by subtraction; syscalls are negligible)

`strace -c` totals: sync ~10 ms, fuse ~1.5 ms, rg ~7.6 ms of syscall
time (futex down to 41 calls from the 217 of the old reading — the
pool-gating work since has already drained the wait side). The ~0.8 s
is userspace CPU with modest allocation (fuse: 34 brk, 37 mmap).

- Process startup + arg parsing: ~5 ms (vector-decline path, exits
  before any DB/pipeline work).
- Tokio runtime: inside the 12 ms rg path (rg also runs under the
  runtime) — not a hotspot.
- DB open: ~1 ms each (explain − fuse = 2 ms covers a second open +
  full hydration + context render). Rules out every open-count theory
  as a primary: sync's 3 warm opens ≈ 3 ms, explain's 2 ≈ 2 ms.
- Recall + render: bounded by invariances — `--fuse` (3 routes +
  fusion) costs the same as `--fts` (1 route), and the 11-query M1
  fused band is 0.79–0.84 s narrow-through-broad alike. Recall is
  low-ms; the lemma route and RRF fusion add nothing measurable.
- Remainder, ~810 ms on every recall invocation and every warm sync:
  `NlpPipeline::en_default()` construction. It is built
  unconditionally in `recall_on_index` (every Fuse search, every
  `fused_hits` incl. explain), the single-route path (even `--fts`,
  whose plan has no lemma route), every MCP explain call, and once
  per sync in `ingest_workspace_fragments` — where a fully-skipped
  warm sync pays the full 810 ms for zero ingests. Only `--rg` never
  pays it (12 ms total). The rule tables are built in userspace with
  no backing data files (no elevated openat/read in the trace), which
  is why syscall attribution cannot see it — the CLI deltas above are
  the measurement.

## Directives for the cuts (implement in P6b–d, not here)

- P6b (lazy pipeline): gate construction on first lemma-route need.
  Biggest prize is warm sync (0.86 s → ~0.05 s: pipeline + pools +
  walk only). Lemma need is plan-determined (lemma route present?),
  i.e. task correctness — construction stays unconditional once
  needed, never heuristic-gated. Statics stay dead (per-invocation
  ownership retained; laziness shortens lifetimes, never extends
  them across invocations).
- P6c (pool trim): sync-only cost ≈ sync − fuse − walk ≈ 40 ms
  (one `ast_pool` + one single-worker `db_pool` built and torn down
  per invocation). Review worker counts and teardown against this
  number, not against guesses; implement only what profiles.
- P6d (single open): warm sync opens 3× (source-hash listing,
  fragment ingest, node-sync job), explain 2× (recall, hydration),
  search 1×. At ~1 ms each this is small today — thread one handle
  through where the call graph allows without contorting ownership,
  and stop there.
- Regression pins already held for the cuts to protect: full quality
  matrix (file-sets AND rank-1, fused AND rg, vs `results.m5base.jsonl`),
  warm-sync wall strictly down (target < 0.4 s; the lazy pipeline
  alone should clear it), lemma F4/F5-equivalent coverage (P1 gate).
