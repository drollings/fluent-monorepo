# P4 milestone log — L4 honesty (recency gate, layers, quiet-failure pin)

## Discrepancy (roadmap vs tree)

The roadmap states the quiet-failure pin (`l4_rerank_keeps_quiet_failure_named`)
is "already written and already passing on the current tree". It is not:
no such test exists anywhere in the tree (searched). It was written fresh
in this milestone (red-first, exact scores) instead of hardened in place.
Related structural fact found en route: `GraphIndex::rerank` has zero
production callers (only unit tests) — the gate's live effect is nil
today, so the unit battery below carries the mechanism proof and the
matrix ablation guards against accidental wiring drift.

## P4a — recency gate

`L4_RECENCY_WINDOW_MS = 86_400_000` (24h) + `now_ms: i64` clock param on
`rerank` (tests pass it explicitly — deterministic, no sleeps). Boost
layers apply to inside-window hits only; outside-window hits keep RRF
score and order; anchors stay age-blind; the role tiebreak is gated with
the boosts so outside-window order is RRF order without exception.

Two design corrections during review, both evidence-backed:
- Max-relative (window vs freshest candidate) was implemented first and
  REJECTED: uniform-old sets are degenerate-transparent under it, so the
  calibration's all-old probes boosted and failed. Absolute (vs caller
  clock) holds them. Existing goldens (mtime 0) pass `now_ms = 0`,
  preserving today's behavior exactly.
- Boosted scores are written back into `candidate.score` (3 lines) so
  score and rank agree post-call; the pin's exact-score mandate is
  otherwise unobservable. Single-application discipline documented
  (re-running compounds). Zero matrix effect: rerank is unwired.
- Naming: recency everywhere, never decay (gate, not a curve).

Calibration: window fit to the owning live tree's mtime distribution
(853 files: session cohort ≤ ~3h, day-scale gap, settled base ≥ ~7d;
24h sits in the gap). Negative control: the no-fix list (stale content,
missing files) — stale files must not be rescuable by L4. 5/5
outside-window probes hold RRF rank (call / dependent / same-file /
transitive / role-tiebreak layers); each proven red-first by forcing the
gate open (pre-gate orders: run jumps other; a.ts jumps both solos;
zeta jumps solo; x jumps s2; b-old beats a-old). Scope layer shares the
identical `fresh` flag but has no dedicated probe (nested-scope harvest
fixtures are disproportionate here) — stated gap, not hidden.

## P4b — layered precedence

Boost arithmetic is bit-identical (frozen values); the change makes the
purchase order explicit in code (layer comments + precedence rule:
same-file first-match over dependents-promotion, never stacked) and in
the `rerank` contract docs. Proof: the three pre-existing rerank goldens
pass unmodified. LLM guesses explicitly not a layer (no-fix list).

## P4c — pin + no-fix list

`l4_rerank_keeps_quiet_failure_named` (stale-promotion): order +
exact scores (1.00 / 0.40 / 0.10, 1e-12) — red pre-gate with the stale
caller promoted. No-fix list in the `rerank` contract docs: stale
content, unrecalled truth, unresolved specifiers (+ LLM guesses).

## Gate

Standard gate 1247/0, workspace clippy clean, `lint-live-ai` clean,
M4 compat (`explain_cli`) green. Ablation (`m5_fused.py` 11×5,
`results.p4post.jsonl`): zero movement vs `results.m5base.jsonl` on
file-sets AND rank-1, broad probes (S2/S3/F3) included. §8 deviation,
stated: the vector leg cannot be ON (no embedding backend in this
environment — established earlier), so both sides run FTS+lemma on
identical corpora; with rerank unwired the comparison is
conservative-by-construction. Zero roadmap IDs in added lines.
