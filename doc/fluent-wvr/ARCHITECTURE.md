# fluent-wvr — Architecture

> Descriptive index over `src/fluent-wvr/src/`; the pattern reference is
> `./USAGE.md` and the contract is in `VISION.md`. Every type named below exists in
> `src/fluent-wvr/src/`; the stale-name guard
> (`src/fluent-wvr/tests/doc_stubs.rs`) fails on invented names.

## Module table (from the SKILL, verified against source)

| Module | Purpose | Path |
|--------|---------|------|
| `traits` | `WvrComponent`, `WvrWorkUnit`, `WvrFieldAccess`, `WvrDescribable`, `FieldError`, downcast helpers (`wvr_component_downcast_ref`/`mut`, `describe_wvr_work_unit`) | `src/fluent-wvr/src/traits.rs` |
| `work` | `WorkContext` (four channels: `outputs` typed, `structured` JSON, `data` boundary-only, `metadata` dynamic; dedicated `cancelled: Arc<AtomicBool>` flag — `set_cancelled`/`is_cancelled`/`cancel`/`cancel_flag`, never string-keyed `"cancel"` storage), `WorkError`, `WorkOutput` | `src/fluent-wvr/src/work.rs` |
| `wrapper` | `Instrumented`, `ComponentAdapter`, `ComponentCascade` (`execute_first_ok` + typed `execute_typed`, `with_units`/`with_work_units`, `push`/`push_work_unit`), `MiddlewareChain`, `Pipeline`, `SuffixedComponent`, `retry_call` | `src/fluent-wvr/src/wrapper.rs` |
| `capability` | `WvrCapability`, `CapabilitySet`, `CURRENT_CAPS`, `check_capability`, `FsCapability` (the capability task-local boundary lives here by design — shared with `fluent-db` with no dependency cycle — alongside `capability_aware_fs`) | `src/fluent-wvr/src/capability.rs` |
| `ladder` | `first_accept_in_order` / `first_accept_in_order_sync` plus the infallible-`Option` specialization `first_some_in_order_sync` (no second walker anywhere) | `src/fluent-wvr/src/ladder.rs` |
| `runtime` | `WvrRuntime`, `NoopRuntime` (shared via the `noop_runtime()` singleton — `WorkContext::default`/`for_unit` reuse one allocation) | `src/fluent-wvr/src/runtime.rs` |
| `store` | `OutputStore` typed handoff accumulator | `src/fluent-wvr/src/store.rs` |
| `boundary` | `repair_boundary`, `decode_boundary` tolerant LLM-output codec | `src/fluent-wvr/src/boundary.rs` |

## Load-bearing invariants

- `WvrWorkUnit::execute` is synchronous, non-blocking, and side-effect free
  beyond its return value; the supervisor owns retry/backoff/timeout.
- `set_field` takes `&mut self`: configure before `Arc`-wrapping, or use
  interior mutability inside the implementation.
- `field_names` and `describe` are `&self` instance methods (object-safe
  through `dyn WvrComponent`); never `static fn`s.
- `run_gated_blocking` contains panics on every runtime flavor, returning
  `BlockingJoinError` instead of unwinding through the executor.
