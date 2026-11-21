# Polish P4 log — direction-weighted context: failed calibration, nothing shipped

Date: 2026-09-11. Name note: `P4_NOTES.md` in this directory already
records an unrelated rerank/recency series, so this record lives under
a distinct name rather than overwriting it.

## What was built (then reverted)

- Narrowness trigger `is_narrow_context(hits, anchors)`: true iff the
  fused table covers at most 2 distinct files AND yields at most 2
  anchors. The trigger measures recall sparsity — a producer-side
  confidence proxy for "the table found little" — explicitly not task
  relevance; it was specified to reorder only, never exclude.
- Ordering parameter on the single context builder
  (`build_context_lines_ordered(..., dependents_first)`; the existing
  `build_context_lines` delegated with `false`, broad path
  byte-identical by construction), wired in the explain command:
  narrow tables render dependent lines before dependency lines inside
  the unchanged budget of 12.
- Red-first unit tests for both (trigger boundary 2-fires/3-does-not,
  reorder flips mixed-direction lines with set-equality, stable hint
  equals the default).

All of the above was verified green, then fully reverted (no residue
in source; build warning-free). This log is the milestone's output.

## Control arm (M4 sweep table reproduced)

Connected star fixture (hub + 12 spokes + 2 seeded distractors),
fresh index+sync per run, current binary, 2 reps per query,
byte-stable throughout:

| Query | Table recall | Marginal gain | Context | Distractors in ctx |
|---|---|---|---|---|
| CQ1 broad | 0.077 | +0.923 (= 1.000 total) | 12/12 spokes | none |
| CQ2 narrow-kind | 1.000 | +0.000 | 4 dep lines | none |
| CQ3 narrow-kind | 1.000 | +0.000 | 12 dep lines | none |

Cap-12 (+0.923) and cap-5 spot point (+0.385) both match the M4 sweep
table exactly. Seed-distractor absence re-asserted at every query.

## Experimental arm (zero movement — and why)

With the wiring live, output on the fixture was byte-identical to
control on all 3 queries. Root cause, per query:

- CQ1: trigger fires (2 files / 2 anchors) but all 12 edges are
  dependency-direction (star topology: the hub has only dependencies)
  — reordering a single-direction list is a no-op.
- CQ2: trigger does NOT fire (10-file table is rich, not sparse) —
  the stable path runs, literally the old function.
- CQ3: trigger fires but all 12 edges are dependency-direction —
  no-op, and truth is already fully in-table so context precision is
  structurally 0 under any ordering.

Extended calibration: all 12 semantic paraphrase queries over the
300-file real-code corpus produce 10-hit (rich) tables — zero narrow
tables in the semantic set. Out-of-corpus controls empty (3/3).

## Mechanism proof (where the effect IS observable)

A 3-file chain fixture (dependent importer / anchor / dependency,
mixed uncovered context, 1-file table): the narrow query rendered the
dependent line first; expansion order would render the dependency
first. Reorder-only confirmed (same set, same strings). So the
mechanism works — the calibration corpora simply contain no query
with both (a) a sparse table and (b) mixed-direction uncovered
context with truth headroom. CQ2/CQ3 narrow-query context precision
is 0 by construction (truth already recalled in-table), so "strictly
up" is unsatisfiable on this fixture under ANY trigger variant: even
a trigger forced open on CQ2 meets a single-direction context.

## Verdict against the pre-registered ship criterion

- Narrow-query context precision strictly up: FAIL (unobservable —
  zero headroom on the fixture, zero narrow tables in the semantic
  set).
- CQ1 marginal gain unchanged at 1.000: PASS.
- Zero movement on held-out recall: PASS (EF2/EF4/EF6/EF8 +
  ES2/ES4/ES6 all stable across reps with zero context lines on the
  edgeless corpora; the recall path was never touched).

Criterion fails on its first arm. Per the milestone's own rule the
change ships nothing: reverted, checklist box stays unchecked. A
failed calibration is a result, not a delay.

## What a retry needs

A calibration fixture with a mid-graph anchor: a file that both
imports and is imported by files outside a sparse (at most 2-file)
fused table, where the dependent side carries truth the table misses
and total context exceeds the budget (so ordering decides what the
cap truncates). Until such a fixture exists with hand-verified truth,
direction weighting stays out of the tree. The budget value (12), the
table-dedup rule, and the expansion itself are untouched by this
milestone.
