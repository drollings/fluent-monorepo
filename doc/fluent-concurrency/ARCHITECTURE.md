# fluent-concurrency — Architecture

> Descriptive index over `src/fluent-concurrency/src/`; the pattern
> reference is `./USAGE.md` and the contract is
> in `VISION.md`. Every type named below exists
> in `src/fluent-concurrency/src/`; the stale-name guard
> (`src/fluent-concurrency/tests/doc_stubs.rs`) fails on invented names.

## Module table (from the SKILL, verified against source)

| Module | Purpose | Path |
|--------|---------|------|
| `scope` | `Scope` (`close` cancel-and-drain / `close_join` join-and-drain / `close_sync` / `close_graceful → ScopeCloseReport`, `#[must_use]`, Drop-panics-if-unclosed), `CURRENT_CAPS` re-export | `src/fluent-concurrency/src/scope.rs` |
| `batch` | `SupervisedBatch`, `SupervisedBatchSummary`, `SupervisedBatchConfig { poll_budget, is_retryable, backoff_base: Duration, backoff_jitter_pct, execution_order }` (`EagerCancelOnFailure` default; opt-in `DependencyOrdered` queues units until `DependencyGraph::ready_nodes` fires and never starts doomed dependents), dependency cancellation, per-task retry/timeout driven through `WvrRuntime::sleep` | `src/fluent-concurrency/src/batch.rs` |
| `cache` | `Singleflight<K>` value-free miss-coalescing election (`Election::{Leader, Waited}`); `AsyncLoadCache` — async bounded get-or-load LRU composing it (`get_or_compute[_with]` + `admit` predicate, one upstream fetch per key) | `src/fluent-concurrency/src/cache.rs` |
| `affinity` | `AffinityScheduler`, `ScheduledTask`, aging config | `src/fluent-concurrency/src/affinity.rs` |
| `capability` | `default_capability_set` / `capability_set_with_db` constructors | `src/fluent-concurrency/src/capability.rs` |
| `io` | Capability-gated `fs`/`net` engines + `DbCapability` re-export | `src/fluent-concurrency/src/io.rs` |
| `ladder composition` | `first_accept_in_order[_sync]` composed from `fluent_wvr::ladder`, pinned by `tests/ladder.rs` (no module: the shim is deleted) | `src/fluent-concurrency/tests/ladder.rs` |
| `runtime` | `TokioRuntime` / `TestRuntime` runtime seam | `src/fluent-concurrency/src/runtime.rs` |
| `thread_resource` | `thread_local_resource!` + `with_tlr` per-thread reuse | `src/fluent-concurrency/src/thread_resource.rs` |
| `close` | Close-wake primitives (`CloseWaker`, intra-crate; cross-crate signal is `stream::StreamAbort`) | `src/fluent-concurrency/src/close.rs` |
| `pool` | Facade over leaves: `pool/queue.rs` (`Queue`), `PriorityQueue` (async priority shell, defined in `queue`, re-exported here), `pool/worker.rs` (`WorkerPool`), `pool/result.rs` (`ResultPool`: `try_submit`/`try_submit_all` fail-fast, `submit`/`submit_all` wait), `pool/priority.rs` (`PriorityResultPool`), `pool/limiter.rs` (`Limiter` + `LimiterPermit::depth`), `pool/traits.rs` (`PoolError`, `CapacityError`, `SinkPool`/`RequestPool`/`PriorityRequestPool` with `+ Send` futures), `pool/common.rs` (shared loop), `PoolShutdownMode::{Drain, DiscardQueued}` (`shutdown()` drains, `shutdown_with(DiscardQueued)` ejects) | `src/fluent-concurrency/src/pool.rs` |
| `flow` | `CreditSpec`, `CreditSender` (+`try_send`), `CreditReceiver`, `flow::new`/`try_new` (policy is explicit per entry point, never an enum) | `src/fluent-concurrency/src/flow.rs` |
| `feed_worker` | `CreditedFeedWorker`, `FeedConfig` | `src/fluent-concurrency/src/feed_worker.rs` |
| `credit_pool` | `CreditGatedPool` credit-gated worker pool (`std::sync::Mutex` + `CreditSender::close` wake on drain; post-drain admission fails closed; `CreditSpec` rejects zero initial credit) | `src/fluent-concurrency/src/credit_pool.rs` |
| `queue` | `PriorityOrder` (sync ordering), `PriorityQueue` (async shell; canonical path `pool::PriorityQueue`) | `src/fluent-concurrency/src/queue.rs` |
| `stream` | `StreamAbort` sticky cancellation | `src/fluent-concurrency/src/stream.rs` |

## Runtime-lifetime and HTTP-client ownership

**A pooled resource must never outlive the runtime that created it.** This is
the workspace's most expensive recurring async hazard: a connection handed
back to a client's pool by work spawned on a runtime that is then dropped
leaves the connection stranded with a waker whose runtime no longer exists.
The next caller that checks it out parks forever — no error, no CPU, no
recovery, bounded only by that client's timeout.

Rules:

- Never bridge on a runtime built for a single call.

- Tests must not share a pooled `reqwest::Client` across `#[tokio::test]` runtimes.

- `#![forbid(unsafe_code)]`; `autotests = false` with `#[path]`-wired
  suites plus explicit `[[test]]` targets (`audit_h5`, `pool_paths`,
  `doc_stubs`, `scope_caps`, `scoped`, `pool_submit_all`).
- Lock discipline: `std::sync::Mutex` never held across `.await`;
  poison recovered via `common_core::sync::lock`, never `unwrap`.
- Capability fail-closed: tasks bypassing `Scope`/`SupervisedBatch` see an
  empty `CURRENT_CAPS` and are denied at the first gated call.
