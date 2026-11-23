# Fluent WVR = Fluent, Wrapped, Verified, Reflected.

Idiomatic usage guide for the workspace control plane: which pattern
for which job, the exact trait shapes, and the rules that keep the
patterns composing. Contract: `doc/fluent-wvr/VISION.md`; module
index: `doc/fluent-wvr/ARCHITECTURE.md`.

## Pattern table

| Pattern | Problem solved | Cost | Primary source |
|---------|---------------|------|---------------|
| **Fluent Builder** | Multi-parameter init that callers can't read | Zero — `#[derive(bon::Builder)]` | `dag/src/target.rs` |
| **Trait-Based Reflection** | Schema defined in multiple places; runtime config by name | Zero — `serde` + `FieldAccess` derive | `fluent-wvr-macros/src/lib.rs` |
| **Trait Composition** | Cross-cutting logic duplicated across handlers | Zero — newtype wrappers | `fluent-wvr/src/wrapper.rs` |
| **Trait Objects** | Runtime polymorphism with branching in hot loops | One vtable pointer per `dyn Trait` | `llm/src/embeddings.rs` |
| **Binary IPC** | Executing untrusted code across a WASM boundary | Verified FlatBuffers decode, no `unsafe` | `src/wasm-plugin/src/ipc.rs` (`schema/wasm_ipc.fbs`, `src/wasm-plugin/src/gen/`) |
| **Scoped Ownership** | Repeated malloc/free in batch processing | Zero — RAII scope drop | Throughout |
| **Newtype Handles** | ID type confusion across module boundaries | Zero — same representation | `guidance-types/src/lib.rs` |
| **Unit of Work** | Uniform orchestration of heterogeneous tasks | One trait impl per task | `fluent-wvr/src/traits.rs` (`WvrWorkUnit`; `dag/src/wvr.rs` re-exports the trait surface) |
| **Middleware Chain** | Composable cross-cutting on trait objects | One allocation per layer | `fluent-wvr/src/wrapper.rs` |
| **Component Adapter** | Runtime type adaptation without losing uniform interface | One `Arc` per adapter | `fluent-wvr/src/wrapper.rs` |
| **Structured Logging Context** | Request-scoped observability without manual context passing | Thread-local storage | `fluent-wvr/src/wrapper.rs` (Instrumented) |
| **Runtime Composition** | Full lifecycle: build → configure → wrap → execute → inspect | Zero — uses above patterns | Throughout |

## The WvrComponent interface

```rust
pub trait WvrWorkUnit: Send + Sync {
    fn name(&self) -> &str;
    fn depends(&self) -> &[ArcIntern<str>];   // assets this unit needs
    fn provides(&self) -> &[ArcIntern<str>];  // assets this unit produces
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError>;
    fn default_timeout(&self) -> std::time::Duration { std::time::Duration::from_secs(30) }
    fn type_name(&self) -> &'static str { std::any::type_name::<Self>() }
}

pub trait WvrFieldAccess {
    fn set_field(&mut self, name: &str, value: &str) -> Result<(), FieldError>;
    fn get_field(&self, name: &str) -> Result<String, FieldError>;
    fn field_names(&self) -> &'static [&'static str];
}

pub trait WvrDescribable {
    fn describe(&self) -> serde_json::Value;
}

pub trait WvrComponent: WvrFieldAccess + WvrDescribable + WvrWorkUnit + Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

// `impl_wvr_component!` writes the as_any/as_any_mut body — never hand-roll it.
impl_wvr_component!(MyConfig);
```

`field_names` and `describe` are `&self` instance methods (not
statics) so they stay object-safe through `Arc<dyn WvrComponent>`.

### Purity contract of `execute`

`WvrWorkUnit::execute` MUST be synchronous, non-blocking, and free of
side effects beyond its return value: no `tokio::spawn` /
`sleep` / `Handle::block_on`, no blocking I/O (emit a `WorkError`
and let the `SupervisedBatch` supervisor handle retry/backoff/timeout),
no unsynchronized shared-state mutation. A `thread::sleep` past the
whole-unit budget holds its worker and completes late (reported
`completed`, never a prompt `cancelled`).

### Errors and outputs

```rust
pub enum WorkError {
    Execution(ExecutionFailure),   // sync failure → summary.failed
    Dependency(String),             // a depends() asset not yet provided
    Timeout { duration: std::time::Duration, unit: String },  // → summary.cancelled
}
```

Only a task *panic* lands in `summary.panicked`. `WorkOutput` carries
`success`, `message`, and JSON `data` (`typed` / `typed_lossy` /
`data_ref` / `data_take` for structured round-trips; `ok` /
`ok_with_data` / `fail` are the plain constructors).

### `WorkContext`

Per-execution environment: `rt: Arc<dyn WvrRuntime>`, `caps:
CapabilitySet`, `metadata: HashMap<String, MetadataValue>`,
`structured: HashMap<String, serde_json::Value>` (JSON handoff for
payloads whose type is unknown at compile time),
`outputs: OutputStore` (typed in-process handoff —
`set::<T>`/`get::<T>`, the primary channel),
`WorkOutput.data` (serialization boundaries only), `dry_run`,
`max_retries`, `timeout`. Constructors: `default()` (dry-run;
`NoopRuntime`), `for_unit(unit, caps)` (single unit, uses its
`default_timeout`), `for_unit_in_batch(batch_rt, batch_caps, mutate)`
(the registration-site helper — `SupervisedBatch::register` and
`register_work_unit` use it internally).

### Prelude and interior mutability

```rust
use fluent_wvr::prelude::*;   // WvrComponent, WvrWorkUnit, WvrFieldAccess, WvrDescribable,
// FieldError, WorkContext, WorkError, WorkOutput, CapabilitySet, DynamicComponent,
// impl_wvr_component, retry_call, ComponentAdapter, Instrumented, and more
```

`set_field` takes `&mut self`: configure Rust structs before wrapping
in `Arc`; WASM/dynamic components use interior mutability
(`set_config_shared(&self, …)` on workspace-registered units).

## Pattern 1 — Fluent Builder

`#[derive(bon::Builder)]` for structs with 4+ fields (never manual
builders). `#[builder(default)]` for optionals,
`#[builder(start_fn = new)]` for the entry point. Validation lives in
`build()` or `register()`, never in setters; decouple construction
from registration (`builder().build()` then `registry.register`
/ `validate_and_allocate`). Skip the derive for 2–3 parameter inits
and for hot-loop construction.

## Pattern 2 — Trait-Based Reflection

Boundary rule: **data arriving from outside the process is a string
at the boundary; data moving inside the process is never a
string.** Pick the cheapest tier:

| Tier | Mechanism | When |
|------|-----------|------|
| 1 | Direct field access | Hot loops, trusted internal code |
| 2 | `serde` boundary serialization | Boundary crossing, type known at compile time |
| 3 | `FieldAccess` derive | Field names from runtime data; WASM configs |
| 4 | `HashMap<ArcIntern<str>, serde_json::Value>` | Schema genuinely unknown until runtime |

```rust
#[derive(FieldAccess, Describable, bon::Builder)]
pub struct ToolConfig {
    #[field(desc = "TCP listen port", min = 1, max = 65535)]
    pub port: u16,
    #[field(desc = "Display name", sanitize = "trim,lowercase")]
    pub name: String,
}
```

Every `WvrFieldAccess` impl must also implement `WvrDescribable` (the
schema is the single source of truth). Never call `set_field` in a
hot loop; never add `WvrFieldAccess` to a type that never crosses a
boundary.

Boundary codec (`fluent_wvr::boundary`): `repair_boundary` /
`extract_members` / `decode_boundary` decode untrusted strings
against the schema — identity on valid JSON, no-panic on arbitrary
bytes, only schema-listed names reach `set_field`.

## Pattern 3 — Trait Composition

Transparent newtype wrappers implement the same trait as the inner
type and add one cross-cutting concern; the compiler inlines them
when applied *before* type erasure:

```rust
let unit = Instrumented::new(MyWorkUnit::new(), "ingest_yago");
registry.push(Arc::new(unit));   // one vtable boundary total
```

Composition order (outer → inner): rate limiting, auth, tracing,
timing, retry, validation, handler. Retry composes
`common_core::retry` (async `retry_async`, sync `retry_call` —
never a blocking sleep in `execute`); supervised async retry lives
in `SupervisedBatch`.

## Pattern 4 — Trait Objects

`dyn Trait` + `Arc<dyn Trait>` for 2+ implementations stored in a
registry (uniform handles, shared ownership, `Send + Sync`
everywhere). Generics / `impl Trait` for single-implementation hot
paths; concrete types otherwise. Never `dyn Trait` with one
implementation; never a speculative trait. Rust cannot serialize
`dyn Trait` — use a tagged enum wrapper for configs. (One measured
exception: the router's `PipelineOrchestrator` keeps a typed
per-request handoff next to the uniform handles to skip a
serialize→deserialize round-trip per request. Do not copy it.)

## Pattern 5 — Binary IPC (verified FlatBuffers)

Host↔guest messages are versioned, self-describing FlatBuffers
envelopes, verified before trusted: every decode checks the magic
identifier, schema version, and size cap, and rejects kind-mismatched
or truncated buffers with an error — never a coerced almost-answer.

Schema: `schema/wasm_ipc.fbs` (`ExecuteRequest`,
`ExecuteResult`, `ContentNode`, `WiringNode`/`WiringEdge`/`Wiring`,
root `Envelope { version, kind, … }` with identifier `"GRPH"`).
Generated tables: `src/wasm-plugin/src/gen/` (checked in; the
golden byte vectors in `tests/ipc_goldens.rs` are the drift check).

```rust
// Encode: build the table, finish the buffer. No manual offsets.
let bytes = ipc::encode_request(&request)?;

// Decode: verify first, read only after the verifier passes.
let decoded = ipc::decode(&bytes)?;  // rejects bad magic, version
                                      // mismatch, oversize, truncated
```

Rules: verify every decode before any other field read; never trust
guest numbers (host fuel/time/capability only — `consumed_fuel`
stays reserved at 0); no `unsafe` (bounds-checked slot reads, never
`transmute` or `read_unaligned`); schema changes append new slots
(never reuse) and update the golden vectors; exactly one IPC story.

## Pattern 6 — Scoped Ownership

Own every task in a `Scope` (or a `SupervisedBatch`, same install
discipline): `let _guard = scope.defer();` (RAII `close_sync`) or
`scope.close().await`. Dropping without closing panics. For batch
processing, scoped functions with local `Vec`s; RAII drops
everything at scope exit.

## Pattern 7 — Newtype Handles

Wrap ID-like primitives (`struct NodeId(i64)`) so module boundaries
cannot confuse them. Zero cost (same representation).

## Pattern 8 — Unit of Work

Every orchestratable task implements `WvrWorkUnit` (and
`WvrFieldAccess` + `WvrDescribable` + `impl_wvr_component!` when runtime
configurable); registries hold `Arc<dyn WvrComponent>` and dispatch
uniformly. Behavior-only units that never need field access or schema
skip the reflection surface and implement `WvrWorkUnit` alone — they
register via `SupervisedBatch::register_work_unit` and compose via
`ComponentCascade::with_work_units` / `push_work_unit`.

```rust
let mut registry: Vec<Arc<dyn WvrComponent>> = Vec::new();
registry.push(Arc::new(Instrumented::new(CommandUnit { /* … */ }, "build")));
registry.push(Arc::new(WasmWorkUnit::new("tool", plugin)));
for unit in &registry {
    let output = unit.execute(&ctx)?;
    if !output.success { /* … */ }
}
```

`execute` stays sync/non-blocking (see the purity contract). Add
`default_timeout`/`type_name` overrides only when the second
implementation requires them.

### WASM plugin bridge

`WasmWorkUnit` (`src/wasm-plugin/src/node.rs`) wraps one loaded
plugin: `WasmWorkUnit::new(name, plugin)` plus
`with_config`/`with_depends`/`with_provides` builders; `fuel` /
`deadline_ms` / `version` fields with parse/constraint validation
(zero budgets rejected); payload is the serialized config map;
`default_timeout` feeds the supervised executor (the unit never
watches the clock); `set_config_shared` stages per-execution inputs
on workspace-registered units behind `Arc`.

## Pattern 9 — Middleware Chain

For cross-cutting logic *after* type erasure: `WvrMiddleware` /
`MiddlewareChain` layers (one allocation per layer) around
`Arc<dyn WvrComponent>`. Before erasure, prefer newtype wrappers.
Sequential chains compose `Pipeline<'a, T, E>` (single-argument
transforms over one value).

## Pattern 10 — Component Adapter

Runtime adaptation without modifying the component:
`ComponentAdapter::new(arc)` with `with_name_override`,
`with_execute_override`, `with_field_overrides`. Delegates every
method it does not override. `set_field` validates against the inner
first and fails closed (`ReadOnly`) on shared inners rather than
forking state. Unwrap one layer at a time (`inner()`).

First-accepted-wins cascades compose `ComponentCascade`
(`execute_first_ok` / `execute_typed`): `Ok` + accepted wins
immediately, failure verdicts advance, `Err` advances unless the
ladder's stop predicate fires. Build from full components with
`with_units` / `push`, or from behavior-only `WvrWorkUnit`s with
`with_work_units` / `push_work_unit` (identical verdict routing).

## Pattern 11 — Structured Logging Context

`Instrumented<U>` wraps any `WvrWorkUnit`/`WvrComponent` with a
`tracing::info!` per `execute` (plus optional latency histogram via
`with_metrics`). Usage:

```rust
let unit = Instrumented::with_metrics(inner, "label", histogram);
// or compose at registration: Instrumented::new(inner, "label")
```

Timing/rate-limiting apply *before* type erasure to preserve
inlining. No standalone log-context type exists; observability is
the wrapper plus `common_core::metrics::LatencyHistogram`.

## Pattern 12 — Runtime Composition

Build → configure → wrap → execute → inspect, same call sites for
Rust structs and runtime-assembled units:

```rust
// Compile-time: builder, configure, erase, execute, inspect
let mut component = ToolConfig::builder().port(8080).build()?;
component.set_field("port", "9000")?;
let handle: Arc<dyn WvrComponent> = Arc::new(component);
let output = handle.execute(&ctx)?;
let schema = handle.describe();

// Runtime (WASM plugin): load, bridge, configure, erase — identical below this line
let plugin = runtime.load_plugin(&wasm_bytes)?;
let mut unit = WasmWorkUnit::new("my_tool", plugin);
unit.set_field("deadline_ms", "5000")?;
let handle: Arc<dyn WvrComponent> = Arc::new(unit);

// Runtime (workspace-registered): per-execution inputs ride shared config,
// staged before snapshotting so the frozen wave carries them
workspace.get("my_tool").expect("registered")
    .set_config_shared(HashMap::from([("query".into(), query)]));
```

## Pattern selection guide

```
4+ constructor params?
  YES → #[derive(bon::Builder)] | NO → fn new() / struct literal
Data arrives as strings from outside the process?
  YES → type known at compile time? YES → serde | NO → schema known at runtime? YES → WvrFieldAccess | NO → HashMap fallback
  NO  → hot loop? YES → direct fields | NO → field name from runtime data? YES → WvrFieldAccess | NO → direct fields
2+ implementations? YES → dyn Trait + Arc | NO → concrete type
Crosses the WASM boundary? YES → FlatBuffers table + verified ipc::decode | NO → normal struct
Batch allocates short-lived intermediates? YES → scoped fn + local Vecs | NO → normal ownership
Integer ID across modules? YES → newtype | NO → plain integer
Needs uniform orchestration (DAG, MCP, WASM)? YES → WvrWorkUnit (+ WvrFieldAccess/WvrDescribable → WvrComponent) | NO → concrete type
Shared execute body differing only in a predicate? YES → fn-pointer array | NO → trait
Cross-cutting concern? Not yet erased → newtype wrapper | already erased → WvrMiddleware
Runtime adaptation? YES → ComponentAdapter | NO → use directly
```

## Thread safety

`dyn Trait` in `Arc` requires `Send + Sync` on every impl.
`WvrFieldAccess` on Rust structs configures before sharing (`&mut`);
on WASM/dynamic components it goes through interior `Mutex`
(`set_config_shared` on shared units); on shared
`Arc<dyn WvrComponent>` a non-exclusive `set_field` is `ReadOnly`.
Newtype wrappers hold no state. `bon::Builder` is per-request and
lock-free until `build()`. Create trait objects on one thread during
init; guard shared registries (`Mutex`/`RwLock` — prefer
`RwLock<HashMap>` for read-heavy registries); drop only after all
concurrent calls complete. `Scope`/`SupervisedBatch` own
`JoinSet`s (not `Sync`); `close().await` or `defer()`, never bare
drop.

## Schema evolution

- `serde`: additive fields carry `#[serde(default)]`; removals use
  `skip_serializing_if`; renames use `serde(alias)`. Migration
  functions for the rest.
- Field attributes: the closed `#[field(...)]` vocabulary is
  `skip`, `desc`, `min`, `max`, `clamp`, `required`, `format`,
  `max_len`, `sanitize`, `pattern`, `coerce`, `parse`, `variants`,
  `tab`, `group`, `tooltip`, `step`, `inline`, `axis`,
  `empty_is_none`, `nested`, `items`, `fixed`, `visible_when`.
  Emission vs presentation: `tab`/`group`/`tooltip`/`step`/`inline`
  emit `x-`-prefixed schema hints only and never change acceptance.
  Numeric bounds bind as JSON numbers; `min_raw`/`max_raw` carry the
  exact decimal spellings.
- Version annotations: `#[field(version_added = "…")]` is
  **Planned, not implemented** — using it fails to compile (the
  unknown-argument fence rejects it), never a silent no-op.
- Binary IPC: append slots, never reuse; bump handling is additive.
- WvrComponent rule: never hand-write `as_any`/`as_any_mut` — there is
  **no blanket impl** (coherence, E0119, forbids it); `impl_wvr_component!`
  is the mechanism.

## Quick reference

1. **Check the source first.** `dag/src/target.rs` for builders, `coral/src/tier_units.rs` for trait objects, `src/wasm-plugin/src/ipc.rs` (+ `schema/wasm_ipc.fbs`) for binary IPC, `fluent-wvr/src/wrapper.rs` for adapters and wrappers.
2. **New multi-parameter construction** → `#[derive(bon::Builder)]` with `#[builder(default)]` for optionals. Never manual builders; never for 2–3 params.
3. **New boundary serialization** → `#[derive(Serialize, Deserialize)]` with `#[serde(default)]` and `#[serde(skip_serializing_if = "Option::is_none")]`.
4. **New runtime-configurable component** → `WvrFieldAccess` (instance `field_names(&self)`), `WvrDescribable` (instance `describe(&self)`), `WvrWorkUnit`, then `impl_wvr_component!(MyType);` — there is **no blanket impl**. Instance methods only.
5. **New cross-cutting logic** → newtype wrapper *before* type erasure; WvrMiddleware after. `Instrumented::new(inner, label)` for timing; `common_core::retry` for retry — never a blocking sleep in `execute`.
6. **New subsystem, 2+ implementations** → trait with `Send + Sync`, stored as `Arc<dyn Trait>`. Never single-implementation `dyn`.
7. **New WASM/binary IPC type** → append `schema/wasm_ipc.fbs` slots, regenerate `gen/`, extend golden vectors. Verify-first decode, never raw casts.
8. **New batch loop** → scoped function with local `Vec`s; long-lived async groups use `Scope::defer()`.
9. **New orchestratable task** → `WvrWorkUnit` (+ `WvrFieldAccess`/`WvrDescribable`/`impl_wvr_component!` when configurable; bare `WvrWorkUnit` alone when behavior-only) → register via `SupervisedBatch::register` (or `register_work_unit` for bare units) for supervisor timeout/retry/panic-fail tracking.
10. **New request-scoped observability** → `Instrumented::with_metrics(inner, label, histogram)`.
11. **New runtime adaptation** → `ComponentAdapter::new(arc)` with name/execute/field overrides; first-Ok dispatch via `ComponentCascade::with_units` (full components) or `with_work_units` (bare units).
12. **New test component** → `fluent_wvr_testutil::StubComponent` builders, never a hand-rolled quad.

Never: raw pointers for vtables; `transmute`/raw casts for IPC; single-implementation `dyn`; `serde`/`WvrFieldAccess` in hot loops; stack-allocated vtable structs (use `Arc::new`); wrapping after type erasure; string reflection in hot loops; `WvrFieldAccess` on types that never cross a boundary; speculative traits; static `field_names`/`describe`; hand-written `as_any`; dropping a `Scope` unclosed; reading `WorkError::Execution` as a panic.

Never add a public API surface without an in-tree production consumer (throwaway rule); scaffold kept for forward compatibility must be explicitly marked as such. Before finishing: `cargo clippy --workspace -- -D warnings`, `cargo test --workspace`, no new `unsafe` without justification, `cargo doc --workspace --no-deps`.

## Companion crate

The control plane above pairs with the `fluent-concurrency`
runtime (supervision, retry, timeout, cancellation). Full usage:
`doc/fluent-concurrency/USAGE.md`.
