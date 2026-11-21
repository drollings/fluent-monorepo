# M4 milestone log — query-time closure expansion in explain (2026-09-11)

Declared behavior change (exactly one surface): `guidance explain`
gains an additive `### Context` section; the hits table moves from the
legacy legs to fused recall under the M1 PORT verdict (recorded
separately below). `search` output byte-identical. REPORT.md §10
re-pins the explain path (behavior changed → re-pin required).

## M4a — compat analysis (first, recorded here)

- Consumers enumerated: CLI `explain` table readers (incl.
  `cli_e2e.rs`), MCP `guidance_explain`, `structure`.
- Default honored: the hits table is never perturbed by expansion —
  context renders as an appended section (additivity pinned by test:
  table bytes identical with/without context).
- The legacy→fused table replace is separately justified: M1c PORT
  verdict (+0.511 mean recall, structural rs-only cause). The port was
  always scoped as "one port, declared"; this log is the declaration
  for the table-content half, the M1 log for the verdict half.
- Scores: fused RRF magnitudes on hit rows; context lines unscored
  (graph signal, not recall — M5 owns magnitude reading).
- Scope (explicit): CLI `explain` wired + calibrated. MCP
  `guidance_explain` DEFERRED — already fused, but closure rows would
  need fabricated `SearchHit`s against its freshness/coverage/render
  contracts with no golden coverage. `structure` DEFERRED — tree
  renderer, no recall anchors. Shared core (`expand_shallow`) is ready
  for both follow-ups.
- Course correction recorded: a first implementation replaced the
  table with fused+closure symbol rows (briefing text diverged from
  the roadmap). The checklist/roadmap review caught it before close;
  reworked to the additive default. The wrong half (transitive
  `expand_closure`, symbol-row rendering) was removed, not kept.

## M4b — bounded expansion

- `DependencyGraph::direct_dependents` (fluent-dag, unit-tested:
  single-hop, self-excluded, absent-empty, unregister-consistent).
- `GraphIndex::expand_shallow` (guidance-core): depth-1 dependents +
  resolved dependencies with provenance (`ContextEdge`: file, anchor,
  direction, family, via). Unresolved specifiers contribute nothing.
  Transitive reachability stays in `dependents_closure` (M3's caller).
- Anchors: top-`CLOSURE_ANCHOR_FILES` (3, L4 precedent) fused files.
  Context lines table-deduped (budget pays for new files only).
- `### Context` lines: one per (file, anchor, direction), families
  merged (`- f — dependent of a via import "s", call "c"`), sorted,
  capped at `EXPLAIN_CONTEXT_BUDGET`.

## M4c — calibration (budget sweep, distractors, held-out)

- Connected 15-file fixture (`/tmp/m4calib`, committed queries in
  `context_golden.jsonl`): 12-spoke hub (import+call edges both
  directions) + 2 seeded distractors (query terms, zero edges).
  Queries CQ1 (broad, 13 truth > limit 10), CQ2 (calls direction),
  CQ3 (distractor as direct answer).
- Metric: marginal gain = recall(table ∪ context) − recall(table);
  distractor presence in context asserts empty (fails the run).
- Sweep (depth-1, table-deduped; every cap rebuilt + fresh
  index/sync, reps byte-stable): uncapped +0.923, 12: +0.923, 10:
  +0.769, 8: +0.615, 5: +0.385, 3: +0.231.
- Pinned: **12** (smallest cap at full marginal gain; CQ1 table
  0.077 → table+context 1.000 — closure rescues what lexical recall
  cannot reach).
- Distractors absent at every cap (structural exclusion, asserted
  across all 6 caps × 3 queries × 2 reps).
- Recorded precision cost (not tuned away): hub-dependency noise on
  narrow queries (CQ2/CQ3 context precision 0 — the budget bounds the
  damage to ≤12 lines; direction filtering is future work, out of
  scope).
- Held-out half of the M1 set (EF2, EF4, EF6, EF8, ES2, ES4, ES6 —
  tuning used only the connected fixture): table parity held on all
  14+3 queries, zero context lines on the edgeless corpora, controls
  empty. No tuning on the test split — stated here.

## M4d — benchmark + gate

- §9 re-meter (pinned budget 12, same runner): explain mean recall
  **0.357 → 0.868**, gap to fuse +0.511 → +0.000 (every cell equals
  fused; REPORT.md §10 re-pins).
- Trace/--help: explain has no trace flag; `--help` six flags stable
  (cargo e2e `explain_cli`: help + not-found + missing-db).
- Flooding: |context| = 0 on all 51 edgeless-corpus runs; ≤12 lines
  by construction elsewhere; out-of-corpus controls empty 6/6.
- Live-fire (connected mini-corpus, manual): query matching 2 files;
  explain adds exactly the unmentioned caller with provenance.
- Cost: explain wall 7–14 ms → ~0.8 s (the fused workload —
  declared); no search re-meter (search assembly untouched).
- Full close gate: six-crate suite + clippy `-D warnings` + lint-live-ai,
  all green (incl. new `explain_cli`, shallow-expansion, context-line,
  direct-dependent suites).

## Cost/return (per standing guidance)

Explain pays the fused price for +0.51 recall; context costs one
row-read hydration + ≤12 lines for up to +0.92 marginal recall where
lexical recall structurally cannot reach (hub spokes). Narrow-query
context noise is the measured price, bounded — not hidden.
