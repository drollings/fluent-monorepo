# wasm-llm-tools — Vision

*What this crate is for and what finished looks like. What is landed today
lives in `ARCHITECTURE.md`.*

## Mission

A language model should call the right tool for the request — not the first
tool in a list, not the loudest name, and never a guess dressed up as a
decision. This crate exists so that tool selection is a calibrated,
auditable procedure: recall what might fit, settle one winner through two
procedures that must agree, run it in the `wasm-plugin` sandbox, and record
exactly why that tool ran.

## Goals

- **Recall before reason.** Keyword search misses paraphrases and embeddings
  miss exact names; neither is trusted alone. Fused recall (reciprocal-rank
  over both arms) proposes candidates, and a labeled control group that must
  stay silent keeps the index honest.
- **Agreement certifies.** One model call is self-doubt standing in for
  correctness and drifts run to run. A gated descent and an independent
  rerank must concur; anything less falls back to recall order, never to a
  guess. Confidence short-circuits spend; only task-value signals gate
  persistence.
- **One tool, fully executed.** Selection emits a single winner, and the
  winner runs as a one-node workspace with the query delivered as unit
  config — multi-tool chains are deferred until selection can emit them.
  The outcome carries its audit trail (tool, path, settled flag).
- **Consumers, not owners.** Coral's L2 tier and guidance's tool-call path
  compose the same `SelectToolUnit` over their own per-process registries.
  This crate owns no models, no stores, no transport — only the procedure.

## What this project deliberately is not

- Not a model selector or inference policy; it orchestrates shared decision
  procedures, it does not pick models or routes.
- Not a tool registry; descriptors are registered by operators and tools,
  this crate only indexes and recalls them.
- Not an execution plane; running belongs to `fluent-wasm-plugin`, and the
  workspace generation contract with it is load-bearing.
- Not a persistence layer; selection results are never cached on confidence
  alone.

## Success looks like

A query with two capable tools runs the calibrated winner and says which
path settled it. An out-of-library query runs nothing and falls through
instead of hallucinating a tool. A pinned tool name runs that tool with
zero model calls, or is rejected as unknown. Every run is reproducible
from bytes plus generation, and every revision is attributable.
