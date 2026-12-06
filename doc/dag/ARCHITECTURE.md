# fluent-dag — Architecture

> Descriptive index over `src/dag/src/`; API details live in
> `./USAGE.md` and the contract in `VISION.md`.
> Every type named below exists in `src/dag/src/`; capabilities are
> interned through `common_core::interner::CapabilityInterner` (shared,
> not reimplemented here).

## Module table

| Module | Purpose | Path |
|--------|---------|------|
| `dep_graph` | `DependencyGraph<K>` — register/unregister/dependents_of/direct_dependents, `topo_sort[_from]`, `unresolved_deps`, `ready_nodes`/`is_ready` | `src/dag/src/dep_graph.rs` |
| `closure` | Transitive-closure DFS shared by the resolver | `src/dag/src/closure.rs` |
| `resolver` | Type-stated core over one implementation: `ResolverAll` / `ResolverNarrow` own `resolve`/`resolve_versioned` (`seed_bits_in`, `resolve_all_core`, `resolve_narrow_one_core`, `plan_from_set_core`); `DependencyResolver::{new, with_narrowing}` delegates outward for the untyped call sites. `ProviderSelection::{All, NarrowOne}`, `ExecutionPlan` (order + names), `ResolverError::{MissingDependency, AmbiguousDependency{name, candidates}, TargetNotFound, CircularDependency}` | `src/dag/src/resolver.rs` |
| `narrowing` | Four-stage provider narrowing (essential → strict-satisfaction → locality → no-dep) + rejected-set durability guard | `src/dag/src/narrowing.rs` |
| `target` | `TargetRegistry`, `Target`, abstract vs concrete targets, self-provision model | `src/dag/src/target.rs` |
| `yamake_loader` | `load_yamake_config` — JSON workflow targets into registry + caps | `src/dag/src/yamake_loader.rs` |
| `hierarchy` | `HierarchyIndex` — DAG-backed ancestors/is-subclass for taxonomies | `src/dag/src/hierarchy.rs` |
| `checkpointed` | `CheckpointedStepGraph::{add_step, checkpoint, complete, ready_steps, rewind_to, cancel_dependents}` resumable pipelines | `src/dag/src/checkpointed.rs` |
| `target_work_unit` | ~~`TargetWorkUnit::from_target` — Target → supervised-unit bridge~~ **pruned** (no production caller) | (`deleted`) |
| `work_unit` / `middleware` | ~~`CommandUnit` shell wrapper, `TimingMiddleware`~~ **pruned** (no production callers) | (`deleted` as marked) |
| `type_inference` / `version` / `error` | Target type inference, versioned imports, `RegistryError`/`ResolverError` taxonomy (`GraphError` lives in `dep_graph`) | `src/dag/src/type_inference.rs`, `version.rs`, `error.rs` |

`fluent-dag` is `fluent-wvr`-free and `tokio`-free: the `wvr`/`adapter` re-export shims are deleted (import those types from `fluent-wvr` directly). New callers prefer the compile-time-checked `ResolverAll` / `ResolverNarrow` API.

## Load-bearing invariants

- `NarrowOne` without a `CapabilityInterner` is a typed error, never a panic.
- Narrowing losers are recorded in a rejected set; the final closure skips them (no include-all leak through alternate paths). Rejection is per (consumer, capability) binding: independently required targets stay runnable, and the recorded winning edges — not re-derived provider matches — order the final Kahn sort.
- Deterministic output: candidates sort by name before filtering; the narrowing fixpoint visits targets in sorted bit-index order.
- Fast path: zero contested capabilities delegates straight to Kahn's, reusing the discovery closure when no version exclusions apply and the resolver is lenient (strict mode recomputes so missing dependencies still fail closed). A transitive abstract node with competing providers for its self-named capability also disables the fast path (seed-only checks would miss it).
