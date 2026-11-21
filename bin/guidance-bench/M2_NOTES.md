# M2 milestone log — graph removal + persisted edges (2026-09-11)

No product behavior changed on any query path (additive APIs + additive
tables + ingest-time row writes). No REPORT.md re-pin (§5.10: M2 logs
here, not on the scoreboard).

## M2a — `DependencyGraph::unregister` (fluent-dag)

- Removes the node's dep row, its entries in both inverted indices, and
  any index key left member-less (a lingering empty key would read as
  "provided" to `unresolved_deps` — the removal must be observable).
  Other nodes' rows are untouched; their now-unsatisfied assets surface
  via `unresolved_deps`.
- Absent node = no-op returning `false`; all queries on absent nodes keep
  today's empty/`None`/`false` semantics (byte-identical callers).
- Tests (`src/dag/tests/dep_graph.rs`): both-directions drop, absent
  no-op, re-register succeeds (kills DuplicateNode-on-update),
  cycle-member removal stays answerable (reachability terminates,
  ordering works).

## M2b — tables + hydration + ingest

- Migration (additive, same `run_batch` precedent):
  `graph_edges(importer, specifier, resolved)` + `graph_symbols(name,
  file, calls_json)`.
- Two deliberate deviations from the named schema, both forced by the
  equality requirement (hydrated graph must equal harvested graph):
  1. `calls_json` extra column — call edges need per-symbol callee
     names, which `(name, file)` alone cannot carry. The table persists
     the full harvested symbol, not just its identity.
  2. Unnamed scopes persist under `name = ""` (calls only, never a
     definition — `assemble` already treats `None`-named symbols that
     way, so the round-trip is exact).
- Same-name definitions (overloads) share one `(name, file)` row with
  unioned calls (merged in Rust before insert).
- `resolved` is NULL at ingest by design: specifiers resolve at
  hydration time against the workspace file set (the same
  `resolve_import`), never per file without a global view.
- One registration path: `build_from_rows(known_files, edges, symbols,
  roots)` reconstitutes `HarvestedFile` inputs (every known file gets an
  entry, even edgeless, so resolution probes the full workspace; rows
  for unknown files are ignored as stale) and calls the untouched
  `assemble`. Verified: zero remaining references to the old path.
- `build_from_db` DELETED (explicitly, not silently): zero callers, and
  it re-read every file's bytes + re-parsed (a full O(corpus) parse
  wearing a hydration name). The hydrated constructor is its replacement.
- Ingest hooks (both fragment-write paths, one shared harvest):
  - Live path (`guidance sync` → `ingest_workspace_fragments`): one
    `AstParser` per sync, harvest per changed file via
    `harvest_graph_inputs` (same harvest `assemble` consumes — no second
    parser, no per-file parser construction), rows written with the
    fragments. Unchanged files keep committed rows via the existing gate.
  - Parallel path (`index_pipeline::commit_file`): harvest rides
    `PreparedFile` from the single-parse `extract_with_harvest`
    (fragments + harvest from one tree, one walk); `CodeExtractor::
    extract_for_indexing` delegates to it (byte-identical output).
  - `delete_file` cleans graph rows (importer + resolved refs + symbols)
    in the same transaction; `drop_index` clears both tables.
  - Graph-write failure after a fragment commit rolls the fragment rows
    back (`delete_file`) so the next sync re-ingests instead of going
    silently stale (the freshness gate would otherwise skip the file
    forever).
- Found + fixed during e2e (test-first): the TS adapter treated every
  `export_statement` as an import node, so `export function f() {
  ... "needle" ... }` harvested a phantom `svc_1.ts → needle` edge
  (first string under the node). `export_statement` now reads only its
  `source` field (`export ... from "mod"` keeps working — pinned by the
  pre-existing `export { x } from "./other"` test; plain exports emit
  nothing). E2e re-verified: 0 edges, 6 symbol rows on a 2-file probe.
- Tests: `search-vector/tests/graph_edges.rs` (round-trip, rewrite
  clears, overload union, delete/drop cleanup); `guidance/tests/
  graph_index.rs` (hydrated-equals-harvested: import/call edges, defs,
  per-file deps + closures; phantom-export control).

## M2c — hydration-cost calibration

- Hermetic probe (`hydrated_build_costs_less_than_reparse_per_file`,
  60 synthetic Rust files, in-test): re-parse ~227 µs/file vs hydrated
  ~96 µs/file → 2.4×, stable across reps. Gate assert
  (`hydrated < reparse`) is green.
- Scale corpus (throwaway run, not committed — hermeticity:
  /tmp/bench-scale, 150 code files): re-parse ~400 µs/file vs hydrated
  ~45 µs/file → 8.8×. Real files widen the margin (parse cost scales
  with bytes; hydration scales with edge/symbol counts).
- Verdict: SHIPS (strictly cheaper per file on both corpora).

## Gate

`cargo test -p guidance -p guidance-core -p search-vector -p fluent-db
-p fluent-llm -p fluent-dag` — all green; `cargo clippy --workspace --
-D warnings` clean; `make lint-live-ai` clean.
