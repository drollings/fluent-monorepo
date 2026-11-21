# M5 milestone log — RRF-magnitude precondition (2026-09-11)

Decision: **(a) keep rank-only RRF with the boundary pinned.** No
fusion code changes; no quality cell moves; the M5a test stands as a
green boundary pin. REPORT.md §11 records verification + decision (no
cell re-pin: cells verified unchanged).

## M5a — characterization (landed red, resolved by decision)

`rank_only_rrf_boundary_two_mid_ranks_outvote_one_top_rank`
(`guidance/tests/query_fusion.rs`): X=[Fts#1] vs Y=[Lemma#5,
Vector#5] — landed red as required (diffuse 2/65 ≈ 0.0308 beats
precise 1/61 ≈ 0.0164), converted by the M5b record into a green pin
asserting the exact arithmetic. The pin names any future scoring
route (L4 especially) as the re-opener; changing it without the
blast-radius re-meter is a violation.

## M5b — blast-radius measurement (full paired matrix)

- Baseline (current binary, no fusion change): full A/B/C re-run —
  fresh 4.10 s / warm 0.85 s (REPORT: 4.09/0.90), every fused cell
  identical to the pins (F1–F6b, S1–S4; `results.m5base.jsonl` saved).
  Zero drift from M2–M4 on any search cell (ablation baseline).
- Spike (c) precise-hit guard (Fts rank-1 partition, RRF within):
  **zero movement** on all 11 queries (file-sets and rank-1
  identical) + all 12 existing fusion goldens green. The S1-shaped
  case does not occur in the matrix — the rule would only ever fire
  in unmeasured cases. REJECTED: shipping ordering power with zero
  measured effect is pure risk (Fts#1-on-junk vs consensus), no
  measured return.
- Spike (b) magnitude-aware (per-route max-normalized sums):
  recall identical everywhere; rank-1 flips F3/F4/S2/S3 stay
  inside truth sets (neutral); characterization stays red; BREAKS
  existing golden `fuse_ignores_unfound_recalls`. REJECTED:
  model-unsound inputs (lemma-route scores are constant 1.0 —
  every lemma hit normalizes to full weight; FTS scores are
  unbounded −BM25), no gain, plus score-semantics churn across
  search/MCP/explain displays.
- Vec leg + on/off ablation: NOT re-runnable here (no embedding
  backend in this environment; `vec.jsonl` pins cited, not
  re-verified — stated). Decision risk from the gap: none — the
  options touch fusion ordering only; vector engagement and
  lemma/fts behavior are identical under all three (the measured
  FTS+lemma matrix is the decision surface).
- Stance (axis note): RRF sums are an ordinal composite over
  incommensurable within-route orders, not confidence. Summing
  magnitudes would assert a stronger commensurability the scores
  cannot support (constant lemma scores prove it). Precise-hit-wins
  is not guaranteed at 3 routes — consumers must not read fused
  scores as magnitudes (M4's 0.00 closure convention already
  respects this).

## M5c — implementation (option (a): the pin)

- Spike code fully reverted (`fusion.rs` byte-identical to HEAD —
  verified via `git diff`: empty).
- Characterization converted to the boundary pin (green, exact
  1/61 vs 2/65 assertions).
- No re-meter needed beyond the baseline (fusion unchanged —
  `results.m5base.jsonl` IS the verification); no REPORT cell
  re-pin (nothing moved).

## Gate

Close gate + `make lint-live-ai` (below) green; fusion goldens
12/12; full matrix on file as verification.

## Cost/return (per standing guidance)

Zero-cost milestone by design: the value is the proven statement
replacing the standing warning. Rank-only RRF at 3 routes is now
bounded-safe-by-record (boundary pinned, blast radius measured on
both change options, matrix re-verified), and L4-as-scoring-route
has a gated entry condition instead of an incident.
