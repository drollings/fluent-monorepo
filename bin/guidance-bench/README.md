# guidance-bench — historical bench harness

Status: archived reference. The maintained path for orchestrator-cost
measurement is the in-tree subcommand:

```
cargo build -p guidance
./target/debug/guidance benchmark --workspace <ws> --db <ws>/.guidance.db \
  --tasks <tasks.jsonl> --format json
```

`guidance benchmark` compares indexed `explain` vs unindexed literal
grep vs wholesale file loading per query (wall time + estimated tokens
+ file-level recall/precision) with no model calls and no external
binaries. See `guidance benchmark --help`.

## What lives here

- `measure.py` — process-tree peak-RSS + wall-time harness (one JSON
  record per run). Still works standalone for ad-hoc measurements.
- `gen_scale.py` — deterministic scale-corpus generator (120 Rust +
  30 TS + 10 Markdown files). Run it to (re)create the corpus the
  goldens below were built against (writes `/tmp/bench-scale`).
- `*_golden.jsonl` — task files (`id`, `query`, `relevant`, plus
  corpus/kind annotations). This exact shape is accepted by
  `guidance benchmark --tasks` (extra fields ignored, `relevant`
  folded to basenames), so the goldens remain usable without these
  scripts. The `__ALL_160__` / `__ALL_RS_120__` shorthands are a
  property of the old analyzer, not the format — expand them before
  use if needed.
- `run_*.py` / `analyze_*.py` — the 2026-09 zg-vs-guidance comparison
  drivers and scorers. They require the `zg` binary and the `/tmp`
  corpora above; they are kept for provenance, not maintained.
- `*_NOTES.md`, `REPORT.md`, `SEMANTIC_FLOORS.md`, `RE_PIN.md` —
  iteration notes from that comparison. Historical record; the
  floors they pin predate the current recall path.
- `results.m5base.jsonl` — one pinned historical run. Data, not code.

## Regenerating the scale corpus

```
python3 gen_scale.py   # writes /tmp/bench-scale
```
