# fluent-mcp — Vision

> Status: Implemented (M4: taxonomy, registry, transport, sources;
> M5: fan-out + merge). The guidance adapter lives in the
> guidance tree, never here.

## Mission

`fluent-mcp` is the federated MCP knowledge-base server: transport,
taxonomy, registry, fan-out, and merge over pluggable knowledge
sources. A master MCP server aware of hosts (nodes), their domains
(KB kinds), scopes (how broad or narrow), and intent routes each
query to the right sources — singly or simultaneously — and every
hit carries its provenance end to end so agents always know which
source answered.

## What belongs / what does not belong

Belongs: `taxonomy` (pure data: nodes, descriptors, scopes,
provenance tags); `source` (`KnowledgeSource` trait + hermetic
stubs); `registry` (named `Arc<dyn KnowledgeSource>` handles);
`server` (one registry + one budget set + one fan-out/merge path);
`transport` (shared `common_core::jsonrpc` envelope + serve loop,
M15; in-crate dispatcher + strict validation); fan-out
(M5, over `fluent-concurrency` pools) and rank-space merge (M5, with
a boundary-local RRF formula mirroring the shared kernel — pinned by
test, never a second tuning).

Does not belong: retrieval of any kind (sources retrieve; this crate
routes and merges); `guidance` or any domain import (the boundary
gate `tests/no_domain_imports.rs` fails the build on one — the gate
now names `common-core` as foundation, per the M15 amendment); a
second JSON-RPC envelope, registry, fan-out combinator, cache, or
retry math (all owned by `common-core`, `fluent-wvr`, or
`fluent-concurrency`).

## Consumers

`guidance` (binary + `guidance-core`) implements `KnowledgeSource`
and registers its nodes; future language KBs (C/C++ via the existing
tree-sitter adapters) register the same way. No consumer imports
this crate to reach retrieval — only to serve it.

## Non-goals

- Not a retriever, indexer, or embedder host.
- No ambient defaults: unknown sources and methods are named errors,
  never silent fallbacks.
- No cross-corpus score comparison: merge is rank-space (RRF),
  never raw-score numerology.
- No persistence trait on sources until a second consumer needs it.
