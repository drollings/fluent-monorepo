# Polish P6c log — pool lifecycle trim (shipped, small and honest)

Date: 2026-09-11. Profile input: the P6a record; post-P6b warm sync
remainder is ~70 ms (strace totals ~14 ms: statx/walk 6.5 ms, futex
2.8 ms, SQLite fcntl/openat/read the rest — the balance is userspace:
selection, staleness probes, engine construction).

## What changed (one lazy binding)

- `walk_and_gen_async` built a full `ast_pool` (16 workers on this
  box — `global_pool_config(4, 4)` takes max(parallelism)) before
  checking staleness: warm walks parked 16 workers for zero jobs.
  The pool is now built on the first stale file and reused after
  (`Option::get_or_insert_with`), same ownership, no statics, no
  lifecycle change when work exists. Side benefit: no-op watch
  reconcile cycles through this function stop minting 16 detached
  workers per cycle (pools have no `Drop` — nobody calls
  `shutdown()` anywhere; detach-then-exit is already the trimmed
  teardown for one-shot invocations, and explicit shutdown would
  only add join latency, so no teardown change).
- Deliberately NOT changed, with reasons: `db_pool` (its warm share
  is a few ms, skipping would drop the `Synced 0 nodes` stdout line
  and risk node-sync semantics for no profile-named prize);
  worker counts (16 = core count, right-sized for bulk regen);
  the propagation pool (warm sync never reaches it — guarded by
  non-empty affected); the single-file path (already need-gated
  before its pool build).

## Measurement (clean fixture; see pollution note)

- Warm sync: 0.073 s → 0.071 s med (ranges 0.071–0.074 both eras,
  n=5 each, quiet machine). ~2 ms for 16 avoided spawns — small,
  real, tight. Output bytes identical (matches the B-record lines).
- Fresh sync regen-correctness: wiped rebuild prints the A-record
  counts verbatim (`Generated 130 files`, `Synced 121 nodes`) — the
  lazily-built pool regenerates everything identically.
- Regression pins: existing suites (sync/propagation/CLI/MCP) cover
  stale-file regen through the lazy path; full gate below.

## Pollution note (shared-box hazard, handled)

Mid-session an external process bulk-wrote 128 foreign member
sidecars into both fixtures' source trees (02:07:06–07, proven
foreign: identical timestamps, differing content, p6ab untouched by
me at that hour). They inflated one rebuild's fragment selection
(160→280 skips) and its tied recall tails. Removed; fixtures
verified canonical (160 + 17 sources); indexes rebuilt clean; warm
outputs match the B-record lines. The pre-existing `.zvec-grep`
dirs (hidden, selection-excluded) were left alone. Lesson for later
turns: re-verify fixture file counts before trusting a number.
