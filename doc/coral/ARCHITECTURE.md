# coral-context — Architecture

> `doc/coral/OVERVIEW.md` and `doc/coral/DETAILS.md` describe an
> earlier Zig-era design; their `src/**/*.zig` paths no longer
> exist. This document is the current index over the Rust tree
> (`src/coral/`, package `coral-context`; the `coral` binary in
> `src/bin/coral` serves `coral mcp` (JSON-RPC over STDIO) and
> `coral ingest` (batch RDF/Turtle load); `src/bin/guidance` is the
> separate guidance binary).

## Module table

| Module | Purpose | Path |
|--------|---------|------|
| `db` | `Library` graph store: `db/nodes.rs::{insert_node, insert_nodes_batch, knn_search}` (FTS sync + HNSW∪brute merge via shared `search-vector` helpers), `db/edges.rs::traverse_from`, `db/schema.rs` (FTS via `search-vector::db::init_name_source_fts`), `db/hnsw.rs` (name resolution via `fluent-db::query_rows_in_chunks`), `db/embeddings.rs` | `src/coral/src/db/` |
| `cache` | `cache/reactor.rs` tier cascade over `TierRegistry` (`tier_units::{L2WasmUnit, L3GraphUnit, L4SemanticUnit, L5FrontierUnit}`, `TierRegistry::execute` via shared `ComponentCascade::execute_typed`), `cache/stats.rs`, `cache_l1.rs`, `cache_router.rs` | `src/coral/src/cache/`, `cache_l1.rs`, `cache_router.rs` |
| `mcp` | JSON-RPC 2.0 over STDIO: `coral_query` / `coral_insert` / `coral_traverse` / `coral_stats` handlers | `src/coral/src/mcp.rs` |
| `wasm_runtime` | Delegation shim: re-exports `fluent-wasm-plugin` (`WasmRuntime`/`WasmPlugin`/`ExtismWasmRuntime`, `PluginPool`/`CachedPlugin`). Execution lives in `wasm-plugin` (`WasmWorkspace`, `Executor`); L2 owns selection + tier policy (`tier_units::L2WasmUnit` over `wasm-llm-tools::SelectToolUnit`) | `src/coral/src/wasm_runtime.rs` |
| `packer` | LOD text selection (`get_lod_text` via shared `fluent-knowledge::lod_text_or_last` — requested tier else last non-empty tier else `name`, never an empty string; `PackedNode`) over `Library`; re-exports `fluent_llm::ContextPacker` (single packing primitive, defined in `src/llm/src/context_packer.rs`) | `src/coral/src/packer.rs` |
| `ingest` | Batch RDF/Turtle ingestion (`IngestionConfig`, `IngestStats`, transactional flush; `TripleMapper` whitelist via `PendingNode::is_whitelisted`, `Quad::into_triple`) | `src/coral/src/ingest.rs` |
| `knowledge` / `tier_units` / `wvr` | Knowledge helpers, tier `WorkUnit`s (`L2WasmUnit` wrapping the `wasm-llm-tools` selector; L3/L4/L5 `impl_fieldless!` + `describe_work_unit`), `fluent-wvr` trait bridges | `src/coral/src/knowledge.rs`, `tier_units.rs`, `wvr.rs` |
| `error` / `test_stubs` | `LibraryError` taxonomy; test doubles | `src/coral/src/error.rs`, `test_stubs.rs` |

## Load-bearing invariants

- Canonical store type is `fluent_types::ContentNode` (shared with
  the router ledger); the SQLite table keeps the name
  `context_nodes`.
- No second packing primitive, no second method table: the MCP
  methods are exactly the four handlers above.
- LOD tiers derive from full text, never chained; see `VISION.md`.
