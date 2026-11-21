# fluent-wasm-plugin — Architecture

> Pointer to the crate root (`src/wasm-plugin/src/lib.rs`). Every type named
> below exists in `src/wasm-plugin/src/` once its milestone lands; rows for
> not-yet-existing modules describe the target layout, not the current tree.

## Module table

| Module | Purpose | Path |
|--------|---------|------|
| `ipc` | FlatBuffers envelope codec (encode/decode/verify) | `src/wasm-plugin/src/ipc.rs` |
| `runtime` | `WasmRuntime`/`WasmPlugin` seams + Extism backend | `src/wasm-plugin/src/runtime.rs` |
| `pool` | Content-hash plugin pool | `src/wasm-plugin/src/pool.rs` |
| `node` | `WasmWorkUnit` control-plane wrapper | `src/wasm-plugin/src/node.rs` |
| `graph` | `WasmWorkspace` DAG + generation-guarded revision | `src/wasm-plugin/src/graph.rs` |
| `executor` | Supervised fan-out, host fuel, deterministic merge | `src/wasm-plugin/src/executor.rs` |
| `snapshot` | Wiring + bytes lineage | `src/wasm-plugin/src/snapshot.rs` |
