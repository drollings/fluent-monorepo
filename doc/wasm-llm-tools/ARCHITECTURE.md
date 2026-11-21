# wasm-llm-tools — Architecture

> Pointer to the crate root (`src/wasm-llm-tools/src/lib.rs`). Every type
> named below exists in `src/wasm-llm-tools/src/` once its milestone lands;
> rows for not-yet-existing modules describe the target layout, not the
> current tree.

## Module table

| Module | Purpose | Path |
|--------|---------|------|
| `recall` | Text + semantic recall fused by RRF | `src/wasm-llm-tools/src/recall.rs` |
| `selection` | Decision-descent tool selection policy | `src/wasm-llm-tools/src/selection.rs` |
| `execution` | Single-tool dispatch into `wasm-plugin` | `src/wasm-llm-tools/src/execution.rs` |
