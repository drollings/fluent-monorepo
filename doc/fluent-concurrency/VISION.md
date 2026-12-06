# fluent-concurrency — Vision

> Status: Implemented. This file is the contract: mission, guarantees,
> and non-goals. Usage patterns with examples live in
> `./USAGE.md`.

## Mission

`fluent-concurrency` is a thin, safe, composable extension over Tokio — the
operational resilience of bounded worker pools, credit backpressure, and
supervision batches without reimplementing the scheduler, I/O driver, or
timer wheel. Every task is owned: `Scope`-spawned tasks are cancelled and
drained at `close`, joined at `close_join`, or given a bounded wait at
`close_graceful` (server tasks drain at graceful shutdown); effects are
capability-gated; panics are contained (`SupervisedBatch` cancels only
transitive dependents) and never silently restarted.

## What belongs / what does not belong

Belongs: `Scope` structured concurrency; `SupervisedBatch` failure
containment; `WorkerPool` / `ResultPool` / `PriorityResultPool` pools;
`Limiter` concurrency cap; `CreditFlow` (`flow::new`) chain backpressure;
`CreditedFeedWorker` credit-gated feeds; `ReconnectWorker` gap supervision;
`PriorityQueue` event ordering; `StreamAbort` sticky cancellation;
`tokio_runtime` production backend.

Does not belong: scheduler or I/O driver internals (Tokio's job);
`async_trait` (native AFIT only); automatic restart (containment only);
second copies of `retry_async` (owned by `common-core`) or the ladder
(owned by `fluent-wvr`).

## Consumers (verified `Cargo.toml` dependents)

`fluent-egui`, `fluent-onnx`, `fluent-router`, `guidance-core`,
`fluent-llm`, `spacy-rs`, `memory-plugin`, `fluent-wasm-plugin`,
`wasm-llm-tools`, plus the `coral-router` and `guidance` binaries.

## End-to-end capabilities

A service needing owned concurrency gets it without touching the
scheduler: scoped task trees that drain gracefully on shutdown,
failure containment that cancels only transitive dependents (never
silent restarts), bounded pools with priority lanes, credit-gated
producer/consumer chains with durable spill, sticky cancellation
that frees worker slots mid-turn, and backpressure math shared with
the rest of the workspace.

## Non-goals

- No `tokio::sync::Mutex` where `std::sync::Mutex` suffices (documented
  exceptions, both guards-held-across-await: `CreditSender` in
  `fluent-concurrency`, whose guard crosses `recv().await`, and
  `GgufEmbedding::state` in `fluent-llm`, whose transition guard spans
  context creation and dispose awaits — pinned by test).
- No per-call runtime bridges; `Limiter::run_sync` composes
  `common_core::runtime::block_on` and parks (never for throughput paths).
- The per-attempt timeout bounds the await/retry loop, never a blocking
  body (the H5 zombie characterization is pinned, not fixed).
