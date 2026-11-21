# Bench re-pin procedure (lives beside the harness it governs)

This directory is the single home for the guidance quality bench,
vendored by move (not copy) out of `/tmp/zg_guidance_bench`: runners,
analyzers, golden sets, REPORT history, and milestone logs. `/tmp`
keeps only the corpora fixtures (`/tmp/p6ab`, `/tmp/bench-scale`,
`/tmp/bench-real`, `/tmp/m4calib`) and archived run outputs.

## Layout

- `measure.py` — cold-process wall + peak-RSS harness (every runner
  shells out to it; keep the pipe-draining reader, see REPORT §1).
- `run_bench.py` / `analyze.py` — full A/B/C comparison protocol.
- `run_explain_bench.py` / `analyze_explain.py` — explain golden set.
- `run_context_sweep.py` / `analyze_context.py` — context budget sweep.
- `run_semantic_bench.py` / `analyze_semantic.py` — paraphrase probes.
- `m5_fused.py` / `analyze_fused.py` — fused quality matrix (the gate).
- `gen_scale.py` — deterministic scale-corpus generator.
- `*_golden.jsonl`, `results.m5base.jsonl` — pins. Harness-internal
  paths resolve beside the scripts (`HERE`); corpora and the debug
  binary stay absolute by design.

## Reproducing the gate matrix

1. Verify fixtures first: `/tmp/bench-scale` holds 160 sources
   (120 rs + 30 ts + 10 md), `/tmp/p6ab` holds 17; no stray files
   (a foreign bulk write once poisoned both — check before trusting
   any number).
2. Fresh `index` + `sync` both corpora with the binary under test
   (wipe `.guidance` / `.guidance.db` first; never reuse a warm DB
   across a binary change).
3. `python3 m5_fused.py <out>` (11 queries × 5, fused, limit 10).
4. `BASELINE=results.m5base.jsonl python3 analyze_fused.py <out> <tag>`.

## Movement criteria (all must hold; else the change does not land)

- `drecall == +0.000` on every cell, no `RANK1` flips, no `n` shifts.
- Ordered file-sets byte-identical per cell per rep (compare beyond
  the scorer when in doubt — tied tails follow index rowid history,
  so rebuild determinism matters; see the P6b log).
- rg cells (`search --rg`, same queries) byte-identical — the rg
  path is the control arm for every recall change.

## Re-pinning (changing a golden or the baseline)

Allowed only when a quality cell moves INTENTIONALLY (new capability,
documented sign-off): record the evidence (which cells, why the move
is correct), update the golden/baseline in place, and note it in
REPORT. Re-pinning to silence an unintended move is forbidden —
REPORT re-pins only when quality cells move, never to accommodate
them. Wall/floor numbers are separate (floors pin, walls observe).
