# Polish P6d log — single DB open: profiled, blocked nowhere cheap (no code)

Date: 2026-09-11. Profile input: the P6a record (each open ≈ 1 ms;
warm sync 3 opens ≈ 3 ms of 71 ms, explain 2 opens ≈ 2 ms of 814 ms).

## Open inventory (current binary)

- Warm sync: source-hash listing (`walk_and_gen_async`), fragment
  ingest (`ingest_workspace_fragments`), node-sync job (inside the
  `DbWorkUnit` closure, its own thread). Propagation reuses one
  handle internally already.
- Explain: recall assembly, then hydration for context.
- Fuse search: one open. MCP: zero per-call opens (server holds the
  `Arc` since startup — the pattern to mirror). Status/single-file
  paths: one open each.

## Why nothing is threaded (three structural blocks)

1. `ingest_workspace_fragments` + propagation share would change the
   former's signature, rippling to six test call sites plus the
   caller — for ~1 ms on change-path syncs only (the warm path never
   reaches the propagation open). Contortion, not trim.
2. Explain-side sharing would split the open out of P2's unified
   recall assembly (`recall_on_index` owns open + error strings for
   both `run_search`-Fuse and `fused_hits`) or fork it into a
   handle-accepting twin. Either breaks the assembly the series just
   unified. Contortion.
3. The node-sync job's open cannot be shared across its thread
   boundary (rusqlite connections are `!Sync`); pooling infra to
   hide a 1 ms open would cost more than the open. Hard stop.

All three opens are needs (task correctness — gate hashes, ingest,
node rows), none is removable, none is threadable without contorting
ownership. Per "where profiled": the profile prices the total prize
at ~3 ms warm / ~2 ms explain and names no cut, so this step ships
no code — same precedent as the P4 failed arm. The milestone wall
target (< 0.4 s) stands cleared by P6b (0.071–0.073 s, re-verified
below); quality needs no re-proof (nothing changed).

## Verification (steady state, this turn)

- Fixture stray check: 0 (no recurrence of the 02:07 foreign
  sidecars; `.zvec-grep` dirs untouched, selection-excluded).
- Warm sync ×2: 0.073 s both, output bytes match the B-record lines.
- S1 fused spot: tail ordered-identical to m5base (clean index
  holds). No source changes this turn (working tree = exactly the
  accumulated P1–P3 + P5 + P6b + P6c set); the P6c gate (41 suites,
  clippy, lint) still covers the tree.
