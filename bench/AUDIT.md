# AUDIT — Phase-0 pointer-backed audit (v5 §5)

Status: scaffold. Fill by running the vertical slice, then replace each
placeholder with measured numbers + file:line pointers.

1. Index/schema/pipeline: `src/guidance/src/query/search_db/schema.rs`,
   `fragments.rs`, `query/fusion.rs` (`PRIOR_BOOST=0.05`), `query/gate.rs`
   (keep-all default), `selection.rs` (`skipped_test`), `diff.rs`,
   `sync_engine.rs`, `src/bin/guidance/src/main.rs` (`cmd_sync`).
2. CLI-vs-MCP parity: `src/bin/guidance/src/mcp.rs::handle_guidance_explain`
   (`embedder=None`), `read/engine.rs`, `query_engine.rs`; `tools/list` token count.
3. Hot path: `GUIDANCE_PROFILE=1` + per-stage timings (vector blob scan,
   `live_symbol_excerpt` re-parse, per-call `LazyNlp` init, sidecar I/O).
4. Security/hygiene: ignore files, secret leakage, symlink confinement,
   eval exclusion, untrusted-excerpt delimiting.
5. Token cost: `explain` section tokens on `benchmark_tasks.jsonl`.
6. Baselines: `bench/results/phase0-baseline.json` + parity fixture (pending).
