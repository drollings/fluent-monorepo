# Polish P7c log — bench vendored by move (no code)

Date: 2026-09-11. The quality bench lived in `/tmp/zg_guidance_bench`
since the fixes series; it now lives here, collocated with the binary
and the contract tests it guards.

## What moved (filesystem `mv`, not copy — no git writes in this turn)

- Runners: `measure.py`, `run_bench.py`, `run_explain_bench.py`,
  `run_context_sweep.py`, `run_semantic_bench.py`, `m5_fused.py`,
  `gen_scale.py`.
- Analyzers: `analyze.py`, `analyze_context.py`, `analyze_explain.py`,
  `analyze_fused.py`, `analyze_semantic.py`.
- Golden sets: `explain_golden.jsonl`, `context_golden.jsonl`,
  `semantic_golden.jsonl`, `results.m5base.jsonl`.
- Records: `REPORT.md`, `M2/M3/M4/M5_NOTES.md`, `P2/P3/P4_NOTES.md`,
  `POLISH_P4/P5/P6a/P6b/P6c/P6d/P7a/P7b_NOTES.md`, `SEMANTIC_FLOORS.md`.
- New: `RE_PIN.md` — the re-pin procedure (layout, fixture
  verification, matrix invocation, movement criteria, re-pin rules).

Left in `/tmp`: corpora fixtures (stay by design), archived run
outputs (history, not harness), and foreign `*.py.json` sidecars
from the 02:07 bulk write (not bench files; untouched). The same
bulk write left `*.json` strays under several `src/` trees — also
untracked and untouched here; they are not part of any crate.

## Path edits (required, minimal, verified below)

Harness-internal references (`M`, `BENCH`, `GOLDEN`, `OUT`) now
resolve beside the scripts (`HERE`); the debug binary, corpora, and
historical-output defaults keep absolute paths. Each edited file
carries a one-line `Single home` pointer. Nothing else changed.

## Verification from the new home

- One cell (`C-S1-guide-fuse` × 5) via the vendored `measure.py`,
  scored by the vendored `analyze_fused.py` against the vendored
  baseline: byte-identical file-sets ×5.
- Full C-phase matrix via the vendored runner: drecall 0.000, no
  rank flips, ordered file-sets byte-identical 11 × 5.
- Standard gate: 41 suites exit 0 (one `fluent-llm` artifact-cache
  test flaked under box load mid-session and passed in isolation
  and on re-run — unrelated to this change, which touches no Rust),
  clippy clean, lint-live-ai clean.
