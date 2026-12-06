# `fluent-concurrency` — Lightweight Async Runtime Framework Specification

Thin, safe, composable extension over **Tokio**: bounded worker pools,
credit-based backpressure, priority queues, supervision batches. Tokio
stays the workhorse (scheduler, I/O driver, timer wheel are composed,
never rebuilt). Contract: `doc/fluent-concurrency/VISION.md`.

## 1. Executive Summary

Core rules: every task is owned (`Scope`-spawned tasks are awaited
when the scope closes; server background tasks when the server
drains); effects are capability-gated (DB and knowledge access
require tokens; file/process/network effects are gated wherever a
capability set is installed); 100% safe Rust; `dyn Trait` stays on
the control plane, the data plane uses concrete types and flat
enums.

## 2. Design decisions

- **Supervision is containment-only.** A `SupervisedBatch` catches
  task panics, emits a typed event, and cancels dependent tasks. It
  does **not** restart tasks.
- **Capabilities are per-scope/batch with task-local inheritance.**
  Entering a `Scope` or `SupervisedBatch` installs a `CapabilitySet`
  into `CURRENT_CAPS`; both re-install it in child tasks. Any
  `tokio::spawn`/`spawn_blocking` that bypasses these two entry
  points sees an empty set and fails closed (`PermissionDenied`) —
  there is no ambient fallback.
- **Deterministic testing is record-replay.** The `WvrRuntime` trait
  supports a `TestRuntime` (Tokio `start_paused` virtual time + a
  seeded `fastrand::Rng`).

## 3. Core primitives

**`WvrCapability` — bounded resource access.** Every high-overhead
effect (file system, database, AI inference endpoint, blocking
thread pool) requires a non-cloneable capability token.

```rust
use fluent_concurrency::io::{check_capability, FsCapability, NetCapability, DbCapability};

// In a gated task: fails closed with PermissionDenied when the token is absent.
check_capability(&FsCapability::new())?;
```

Concrete tokens (`src/io/`): `FsCapability` (gated
`tokio::fs::{read, write, metadata}`); `NetCapability` (wraps a
`reqwest::Client`; `http_get`/`http_post` (+ `_with_headers`
twins), `http_post_json_stream`, `tcp_connect`, `client()`);
`DbCapability` (home is `fluent_db`, re-exported to keep the module
path; opens a `SqlitePool`, default 5 connections, WAL mode).
Helpers: `default_capability_set()` (pre-populated with
`FsCapability` + `NetCapability`);
`capability_set_with_db(path)` (also adds a `DbCapability`).

**`Scope` — structured concurrency and region ownership.** A `Scope`
is the fundamental task owner; it is **`#[must_use]`** and requires
explicit close (dropping without closing panics).

```rust
let mut scope = Scope::new();
scope.spawn(async { /* work */ });   // inherits CURRENT_CAPS
let _guard = scope.defer();          // RAII close_sync on drop
// or: scope.close().await -> ScopeCloseReport; scope.close_graceful(timeout).await
// Full close decision tree (close vs close_join vs close_sync vs
// close_graceful[_on]): see "Closing a Scope" below.
```

`Scope::spawn` captures the current `CURRENT_CAPS` and reinstalls it
in the child task. Dropping without close panics (suppressed during
a panic unwind, where tasks are aborted and an error is logged).

**`SupervisedBatch` — failure containment and supervision.** Owns
its `JoinSet` plus a dependency graph, typed event sink,
retry-with-backoff, and per-task timeouts. It is itself a
`Future<Output = SupervisedBatchSummary>`: `let summary = batch.await;`.

```rust
let mut batch = SupervisedBatch::new(runtime, caps);                    // defaults
let mut batch = SupervisedBatch::new_with_config(runtime, caps, config); // tuned
batch.register(unit)?;                              // builds WorkContext from batch rt+caps
batch.register_with_context(unit, ctx)?;            // explicit context (per-unit caps honored)
batch.register_work_unit(bare)?;                    // behavior-only WvrWorkUnit, same supervision
batch.register_work_unit_with_context(bare, ctx)?;  // bare unit + explicit context
// Duplicate name() -> Err(SupervisedBatchError::DuplicateName)
```

Retry/timeout: each unit runs inside the installed `CURRENT_CAPS`
scope, wrapped in `tokio::time::timeout(timeout, …)` (`Duration::ZERO`
disables; timeout fires as `Err(WorkError::Timeout)` → recorded as
`Cancelled(Timeout)`). **Timeout bounds the await/retry loop, never a
blocking body**: a `thread::sleep` past the deadline still completes
late (reported `completed`); `Cancelled(Timeout)` fires only where
the task suspends at an await point (between-attempt backoff). Panics
propagate through `JoinError` and are recorded as `Panicked` (with
dependency cancellation); `WorkError::Execution` lands in `failed`.

Events and summary:

```text
SupervisedBatchEvent::{Completed { name, output }, Panicked { name, info },
  Failed { name, error: WorkError }, Cancelled { name, reason } }
CancelReason::{Timeout, DependencyFailed, Aborted}
SupervisedBatchSummary { completed, panicked, failed, cancelled: Vec<SupervisedBatchEvent> }
```

A panic in task A never propagates to the parent runtime thread;
dependents of the failed task are cancelled, independent tasks and
neighboring batches continue.

**`WorkerPool<T>` — bounded worker pool** (fire-and-forget; discard
results). `new(runtime, cap, queue_capacity, handler)`;
`try_submit` (`Err(Full)` at cap) / `submit` (waits, `Err(Closed)` on
close); `shutdown()`. Workers loop on `select! { shutdown |
queue.pop() }`. For results, use `ResultPool` below.

**Credit-gated variant — `CreditGatedPool<J>`**: a `WorkerPool`
whose `submit` acquires a credit token first; handler releases one
per processed job. `new(runtime, credit_limit, queue_capacity,
handler)`, `submit` (blocks only when credit is exhausted),
`try_submit` (fail-fast on exhausted credit or full queue),
`is_blocked()`, `drain()`, `worker_count()`.

**`Limiter` — lightweight concurrency cap.** `Limiter::new(cap)` /
`Limiter::try_new(cap)` (fallible twin for computed bounds);
`run(f)` (async); `run_sync(f)` (sync↔async bridge via
`common_core::runtime::block_on` — correct only for control-plane
callers that genuinely cannot `await`; prefer async `run` everywhere
else, never on throughput-critical paths); `try_acquire()` /
`try_run(f)` (fail-fast admission gates: `None` at the bound, never
waiting) with `LimiterPermit::depth()` (exact already-admitted peer
count) and `inflight()`/`capacity()` telemetry. Cargo: `default =
["net"]` (networked capability surface on by default); `db`
(pooled-SQLite) is opt-in via `features = ["db"]`.

**Sync ordering — `queue::PriorityOrder<T>`** — `push(item, priority)`
(0 → fast `VecDeque`; non-zero → `BTreeMap`); `pop()` (positive first,
then 0, then negative); `peek`, `len`, `is_empty`, `into_iter`/`drain`
in priority order. O(log P) push/pop. The async close-aware shell is
`pool::PriorityQueue` (same ordering, `push`/`push_wait`/`pop`/`close`).

**`CreditFlow` — chain backpressure.** `(sender, receiver) =
flow::new(CreditSpec { initial, more_after })` (`flow::try_new` for
computed specs; zero `more_after` is refused). Producer:
`sender.send_checked(op)` (returns `Err(CreditClosed)`) or the legacy
`sender.send(op)` (panics on a closed flow); a CAS loop runs while
credit `> 0`, else marks blocked and awaits a bump. A dropped receiver
closes the flow even when unconsumed credit remains, so a closed
sender never starts new work. Consumer: `receiver.recv()` (counts;
sends a `more_after`-sized bump when the counter crosses the
threshold).

**`WvrRuntime` trait** (`fluent_wvr::runtime`): `spawn`, `sleep`,
`now`. Backends: `NoopRuntime` (dry-run/default contexts),
`TokioRuntime` (production; `fluent_concurrency::tokio_runtime()`
gives `Arc<dyn WvrRuntime>`), `TestRuntime` (handle + seeded RNG for
record-replay tests).

**`ResultPool<T, R, E>`** — result-returning `WorkerPool`
(`Fn(T) -> Future<Output = Result<R, E>>`): `submit` (waits when full),
`try_submit` (fail-fast `Pool(Full)`), `try_submit_all` (fail-fast batch),
`submit_with_abort(job, abort)` / `try_submit_with_abort` (abort cancels
the in-flight handler → `ResultPoolError::Canceled`),
`submit_all` (ordered fan-out, waits per job), `shutdown`. One `oneshot`
channel per submit.
`PriorityResultPool` adds priority ordering (`submit(job, priority)` /
`try_submit(job, priority)`; queue sized `cap * 4` by default). Rule:
any ordered first-success walk uses `first_accept_in_order` (below),
not hand-rolled loops.

**`first_accept_in_order` — the first-Ok ladder** (canonical
fallback combinator; lives in `fluent_wvr::ladder` — import it there,
do not add a second walker):

```rust
pub async fn first_accept_in_order<R, E, F, Fut>(
    rungs: impl IntoIterator<Item = F>,
    run: impl Fn(F) -> Fut + Send + Sync,
    stop: impl Fn(&E) -> bool + Send + Sync,
) -> Result<Option<R>, E>
```

`Ok(r)` short-circuits to `Ok(Some(r))`; `Err(e)` continues unless
`stop(&e)` (terminal error, no silent swallow); exhaustion yields
`Ok(None)`. Sync twin `first_accept_in_order_sync` and infallible
`first_some_in_order_sync` included.

**`AsyncLoadCache<K, V, E>`** — async bounded get-or-load with
singleflight (rendezvous is `tokio`-coupled): concurrent misses on
one key run exactly one `compute`; errors are never shared; a
cancelled leader wakes waiters into a fresh election.
`get_or_compute` caches every `Ok`; `get_or_compute_with` takes an
`admit` predicate (rejected values are usable once, never stored).
Rule: async get-or-load with concurrent-miss coalescing composes
this; sync callers use `common_core::cache::LoadCache`.

**`StreamAbort`** — sticky, `Clone` cancellation signal
(`cancel`/`cancelled`/`is_cancelled`); carries no I/O. Wire the HTTP
body's `Drop` to `cancel()` and `select!` upstream reads against
`cancelled()`. `submit_with_abort` on the pools (and
`LlmRequestQueue::submit_with_abort`) races the handler against it.

**`AffinityScheduler<T, R, E>`** — wraps `PriorityResultPool` with
session-aware priority boosting + starvation aging (`AgingConfig`).

**`thread_local_resource!`** — declares a thread-local
`RefCell<Option<T>>`; `with_tlr(&STATIC, |res| …)` takes-or-defaults
for per-thread pooled resources.

**`WorkContext`** (`fluent-wvr::work`): the per-execution
environment (`rt`, `caps`, `metadata`, `structured`,
`max_retries`, `timeout`, ...). Constructors: `default()`
(`NoopRuntime`; panics on `spawn` outside tokio),
`for_unit(unit, caps)` (unit's `default_timeout`), and
`for_unit_in_batch(batch_rt, batch_caps, mutate)` — the canonical
registration-site helper (`SupervisedBatch::register` uses it
internally).

**Wrappers and macros** (from `fluent-wvr`, consumed here):
`Instrumented<U>` (`with_metrics` for latency histograms);
`ComponentAdapter` (runtime name/`execute`/field overrides);
`retry_call` (sync blocking retry — never in `execute` bodies);
`impl_wvr_component!`; `#[derive(FieldAccess, Describable)]`;
`Arc<dyn WvrComponent>` blanket impls as the universal wire type.

## When to use which

| Need | Compose |
|---|---|
| Fire-and-forget jobs, no result | `WorkerPool` |
| Fan out N jobs, collect N results | `ResultPool` / `PriorityResultPool` |
| Just cap concurrency, no queue | `Limiter::run` (async); `run_sync` only where `await` is impossible; `try_acquire` for fail-fast admission gates |
| First success across fallbacks | `first_accept_in_order` (never hand-roll) |
| End-to-end chain backpressure | `CreditFlow::new` (`flow::new`) |
| Supervised units with retry/timeout/dependency cancel | `SupervisedBatch` |
| Async get-or-load, concurrent misses coalesce | `AsyncLoadCache` |
| Stream lifetime signal | `StreamAbort` + `submit_with_abort` |
| Deterministic tests | `TestRuntime` + `tokio::time::start_paused` |
| Async FIFO queue directly | `pool::Queue` |
| Async priority queue directly | `pool::PriorityQueue` (sync ordering alone: `queue::PriorityOrder`) |

## Submit semantics (one rule per pool)

`try_submit` never waits (fail-fast `Pool(Full)`); bare `submit` always
waits for capacity (`Pool(Full)` is the sync fast-path error only).
`submit_all` waits per job, preserving input order. `CreditGatedPool`
additionally blocks on credit in both paths.

| Pool | Fail-fast | Waits |
|---|---|---|
| `WorkerPool` | `try_submit` | `submit` |
| `ResultPool` | `try_submit` | `submit`, `submit_all`, `submit_with_abort` waits for space then races abort |
| `PriorityResultPool` | `try_submit` | `submit`, `submit_with_abort` |
| `CreditGatedPool` | `try_submit` (credit or queue) | `submit` |

## Closing a `Scope` (pick one per scope)

| Call | Waits? | Aborts? | Report? | When |
|---|---|---|---|---|
| `close` | no | yes, then drains | `ScopeCloseReport` | default: tasks must not outlive the scope |
| `close_join` | yes, unbounded | never | `ScopeCloseReport` | tasks must finish on their own; never with parked tasks |
| `close_sync` | no | yes, detaches | none (panics unobservable) | `Drop` paths where awaiting is impossible |
| `close_graceful` | bounded | leftovers after timeout | `ScopeCloseReport` | servers draining on shutdown signal |
| `close_graceful_on` | bounded, runtime-paced | leftovers after timeout | `ScopeCloseReport` | virtual-time tests (`TestRuntime`) |

## Rules

- Bounded construction is fallible-or-explicit: `Queue::new`,
`PriorityQueue::new`, `AsyncLoadCache::try_new`, and every pool
(`ResultPool` / `WorkerPool` / `PriorityResultPool` /
`CreditGatedPool` / `CreditedFeedWorker` / `Limiter`) expose `try_new`
(resp. `try_with_queue_capacity`) returning `Err(CapacityError)` on
zero; `new` panics with the same reason and is reserved for literal
non-zero capacities in tests and examples.
- Bare `submit` waits for capacity on every pool; `try_submit` fails fast with `Pool(Full)`. Pick the verb, not the pool, to choose the backpressure contract.
- Queue homes: both async shells live under `pool::` (`Queue`, `PriorityQueue`); `queue::` holds only the sync `PriorityOrder`. Import shells from `pool::`.
- Raw `tokio::spawn`/`spawn_blocking` only inside `Scope`/`SupervisedBatch` install sites, pool workers, and capability-gated `DbCapability` offload. Every other async effect flows through `Scope::spawn`, `SupervisedBatch`, or a pool — otherwise it loses `CURRENT_CAPS` and fails closed at the first gated I/O.
- No `async_trait` proc-macro; native AFIT only for non-object-safe, non-hot control-plane traits. No `dyn Trait` in per-item loops (`CapabilitySet::get` uses `TypeId`; priority dispatch uses maps).
- No ambient `tokio::fs` / `tokio::time::sleep` in consumer code: gate I/O through capability methods, pace through `Limiter` / `common_core::retry` / `SupervisedBatch`.
- No automatic restart: batches contain, they do not restart.
- Any new dependency-tracking workflow composes `DependencyGraph<K>` (`fluent-dag`), never a hand-rolled graph.
- Any "try A, then B, take the first success" composes `first_accept_in_order` (or sync twin).
