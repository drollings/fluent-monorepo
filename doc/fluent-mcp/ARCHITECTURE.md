# fluent-mcp — Architecture

> Descriptive index over `src/fluent-mcp/src/`. Every type named below
> exists in source; the boundary test
> (`src/fluent-mcp/tests/no_domain_imports.rs`) fails on invented
> imports, and `cargo doc` is warnings-clean.

| Module | Purpose | Path |
|--------|---------|------|
| `taxonomy` | `NodeId`, `FederationNode`, `SourceDescriptor`, `Scope`, `ProvenanceTag`, `TaxonomyError`; pure data + serde | `src/fluent-mcp/src/taxonomy.rs` |
| `source` | `KnowledgeSource` trait, `RankedHit`, `SourceError`, `InMemorySource`, `EmptySource` (the two `dyn`-earning impls) | `src/fluent-mcp/src/source.rs` |
| `registry` | `SourceRegistry`, `RegistryError`; named `Arc<dyn KnowledgeSource>` map, fail-closed duplicates | `src/fluent-mcp/src/registry.rs` |
| `transport` | `MethodDispatcher`, strict `decode_request`/`decode_response`, `JsonRpcHandler` impl — shared `common_core::jsonrpc` envelope types + serve loop adopted (M15); dispatcher + strict validation stay in-crate | `src/fluent-mcp/src/transport.rs` |
| `fanout` | `FanoutBudgets`, `SourceOutcome`, `fan_out` — `ResultPool::submit_all` ordered fan-out, per-source count + wall-clock budgets, scope filtering | `src/fluent-mcp/src/fanout.rs` |
| `merge` | `MergedHit`, `merge`, `merge_with_proximity`, `abstained_nodes`, `rrf_term` — rank-space RRF over positions, node-proximity prior | `src/fluent-mcp/src/merge.rs` |
| `server` | `Server` — registry + budgets + `search`/`search_merged`/`describe`; one serving path, single node is the one-source case | `src/fluent-mcp/src/server.rs` |

## Load-bearing invariants
- Merge reads within-source positions, never raw scores (scales do
  not commute across corpora); ties break by node then id, every run.
- A hit without provenance cannot be constructed through the public
  API (`RankedHit::new` requires the node; re-tagging happens once,
  at the source).
- Empty means abstention, never an error and never junk
  (`EmptySource` is the explicit empty arm); budget overruns truncate
  to a marked abstention, never silence.
- Empty means abstention, never an error and never junk
  (`EmptySource` is the explicit empty arm).
- Unknown sources and methods are named errors, never defaults.
- Scores are source-local ordinals; only ranks cross the merge.
- `WvrWorkUnit` is deliberately absent: no orchestratable task
  exists yet (fan-out in M5 composes pools directly). Add it when
  M5 needs supervision, not before — no speculative traits.

## Reuse verdicts (M15 consolidation)

Adopted from `common-core` (foundation direction — the domain-crate
ban stands): `jsonrpc` envelope types + serve loop (dispatcher and
strict validation stay in-crate), `sync::lock_read`/`lock_write`
(kills the registry `expect`s), `sorted_by_vec` (fan-out/merge/
describe ordering). `fluent-llm` stays as contracted.

Declined with reason (audit closed, not deferred): `vector-search`
RRF weight (would drag rusqlite + fluent-db + hnsw_rs into
transport — the formula stays, pinned by test);
`ConcurrentRegistry`/`KeyedRegistry` (double-`Arc` ergonomics vs the
fail-closed plain-map API); `nonzero_capacity` (a clamp reads
clearer for budgets); `calibration.rs` (threshold math, not rank
math); `LoadCache`/`QueryCache` (M3 stands — string results only);
`vector-math` (no overlap); `fluent-dag` (available, no consumer —
no speculative use); in-fan-out `retry` (none by design; the daemon
caller composes `backoff_ms` per M12).
