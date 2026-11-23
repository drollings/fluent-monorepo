# fluent-wvr — Vision

> Status: Implemented. This file is the contract: mission, guarantees,
> and non-goals. The twelve composable control-plane patterns are
> specified with examples in `./USAGE.md`.

## Mission

`fluent-wvr` is the workspace control plane: one compiler-checked interface
(`WvrComponent` = `WvrFieldAccess` + `WvrDescribable` + `WvrWorkUnit` + downcast) behind
which a native struct, a WASM plugin, or a database-driven config can all be
driven uniformly by any orchestrator. Construction reads like configuration
(`bon` builders), validation surfaces once, dispatch is uniform (`Arc<dyn
WvrComponent>`), and cross-cutting concerns (`Instrumented` timing,
`first_accept_in_order` fallback) compose without touching business logic.

## What belongs / what does not belong

Belongs: `WvrComponent`, `WvrWorkUnit`, `WvrFieldAccess`, `WvrDescribable` traits;
`WorkContext`, `WorkError`, `WorkOutput`, `OutputStore` channel types;
`CapabilitySet` + `CURRENT_CAPS` task-local gating; `WvrRuntime` trait;
`Instrumented` / `ComponentAdapter` / `ComponentCascade` wrappers;
`first_accept_in_order` canonical fallback combinator; the
`WvrFieldAccess`/`WvrDescribable` derive macros (`fluent-wvr-macros`).

Does not belong: domain logic, I/O drivers, retry math (owned by
`common-core::retry`), graph algorithms (owned by `fluent-dag`). Thin
trait boundaries only — no `rusqlite`, no LLM, no `fluent-types` deps.

## Consumers (verified `Cargo.toml` dependents)

`fluent-dag`, `fluent-db`, `fluent-concurrency`, `fluent-egui`,
`fluent-onnx`, `fluent-knowledge`, `fluent-router`, `guidance-core`,
`fluent-llm`, `spacy-rs`, `memory-plugin`, `fluent-wasm-plugin`,
`wasm-llm-tools`.

## End-to-end capabilities

An orchestrator needing uniform control over heterogeneous units —
native structs, WASM plugins, database-driven configs — gets one
compiler-checked interface: build units as configuration, validate
once, dispatch uniformly, gate effects by capability, and compose
timing and ordered-fallback wrappers without touching business
logic.

## Non-goals

- No blanket `impl<T> WvrComponent for T` (would collide with the
  `Arc<dyn WvrComponent>` impl; `impl_wvr_component!` is the mechanism).
- No persistence trait on `WvrComponent` until a second consumer needs it.
- `dyn` at the request boundary, concrete types in the tight loop — never
  a vtable per element in bulk paths.
