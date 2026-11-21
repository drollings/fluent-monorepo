# M3 milestone log — propagation in one-shot sync (2026-09-11)

Declared behavior change (only one): work-done counts move — more files
re-process when dependents exist ("Generated N" lines). DB content
converges to identical-or-fresher, never divergent (asserted below, not
assumed); query output on unchanged corpora byte-identical (spot queries
hold). No REPORT.md re-pin (§5.10: M3 logs here).

## M3a — changed/deleted sets from the ingest pass

- `FragmentIngestStats` gains `changed: Vec<String>` (absolute paths
  ingested this run) and `deleted: Vec<String>` (absolute paths purged).
- Deleted purge (new, live path never had one): rows under the selection
  roots but missing on disk are dropped via the existing `delete_file`
  (fragments + lemmas + graph rows — never a second deleter). Before
  this, deleting a file left its fragments searchable and its graph rows
  hydratable with no signal — the one piece of genuine silent staleness
  on the live path (member JSONs, fragments, node rows and edge rows for
  unchanged files were already convergent under their gates).
- Axis note: seeds are task-correctness (bytes changed/missing); the
  closure below is conservative over-approximation biased to
  over-invalidate. Stated, then measured (M3c).

## M3b — seeds → closure → re-process affected

- New sync order in one-shot `sync`: member-gen pass (unchanged, gated)
  → fragments (gate intact, yields changed/deleted) → hydrated closure →
  forced member regen of affected on-disk files (existing
  `regen_single_file` path) → sidecar removal for deleted (existing
  `remove_sidecars`) → node sync (existing `sync_from_dir`, whose
  watermark gate now runs after regen, so its fingerprint covers the
  affected run and the next sync converges).
- `affected_for_sync` (in `index_cmd`, unit-tested) calls the same
  `dependents_closure` the watch path calls — one traversal, two
  callers. Fail-open: hydration failure re-processes seeds only.
- Two latent bugs found + fixed en route (both required for the gate
  premise "regen is deterministic from unchanged bytes"):
  1. `save_guidance` rewrote byte-identical JSONs (mtime bump on every
     regen → downstream fingerprint flap). Now skips identical writes
     (test-first: red → green). Regen is mtime-neutral on no-ops.
  2. Relative-root `index .` wrote non-canonical `meta`
     (`..lib` / `./lib.rs`) while absolute regen wrote canonical
     (`lib` / `lib.rs`) — every sync rewrote every relatively-indexed
     JSON. `SyncEngine` now absolutizes dirs at construction (lexical,
     no I/O, fail-open) and `gen_with_config`/`guidance_json_path`
     compare like-with-like. Absolute-path callers byte-identical.
- Regression caught by the compat gate: `cli_e2e`
  `index_search_refresh_status_rg_full_flow` went red (forced regen
  refreshed the JSON mtime inside the 1s-stale window — mechanism
  verified, not guessed). Fixes 1+2 restore it: regen is now a byte-
  and mtime-no-op on unchanged files, so the test's timing behaves
  exactly as on the clean tree (verified red→green, 3× stable).

## M3c — probe calibration

- E2E probe (`src/bin/guidance/tests/sync_propagate.rs`, built binary on
  hermetic temp workspaces; red-by-construction pre-M3 — one-shot sync
  had no regen call at all):
  - Importee same-size signature edit (`x + 1` → `x + 2`, pins the size
    arm): affected = {importee, importer} — oracle recall 1.0,
    over-invalidation [] (empty).
  - Leaf edit: affected = exactly {leaf} (must-NOT-fire on importer ✓).
  - Importer's fragment rows byte-equal before/after (content converges,
    never diverges).
- Pre-registered bound met: recall 1.0 required, recorded
  over-invalidation rate 0 on the fixture. (Real-code over-invalidation
  — dense import hubs — costs wall time only, per the stated bias; the
  per-file gates inside the affected set bound the write work.)
- Unit tests (`tests/index_cmd.rs`): closure expansion incl. deleted
  seeds, leaf-only control, empty→empty, ingest changed/deleted
  reporting + purge convergence across all three tables.

## Gate — bounded re-meter (scale, 160 files)

- Fresh: index 0.109s + sync 4.226s = 4.335s vs REPORT 4.092s → +6%
  (+0.24s: one harvest parse per file + graph-row writes — the feature's
  measured price).
- Warm (no changes): 0.846s vs REPORT 0.904s → no regression (empty
  seeds skip hydration/regen; purge scan is one listing + one walk).
- Sample DB equality: `zg_fragments` content hash identical across the
  warm sync (f88b…adb7 both sides) — regen is deterministic, asserted.
- Spot queries hold: S1 fused → mod_042.rs #1, S4 fused → svc_17.ts #1
  (REPORT floors intact, no full-matrix re-meter needed — DB content
  provably converged).
- Full close gate: `cargo test -p guidance -p guidance-core
  -p search-vector -p fluent-db -p fluent-llm -p fluent-dag` all green;
  `cargo clippy --workspace -- -D warnings` clean; `make lint-live-ai`
  clean.

## Cost/return (per standing guidance)

Warm sync is flat; fresh ingest pays ~6% for: deleted-file purge
(correctness), dependency-aware reprocessing (recall 1.0), and the
persisted graph M4 builds on. The per-file gates inside the affected
set keep the recurring cost at the empty-seeds floor.
