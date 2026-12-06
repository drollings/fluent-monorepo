# Monorepo — Crate Overview

How the workspace fits together, crate by crate: what each crate is,
when to reach for it, and what it composes with. This is the map;
the contracts live in each crate's `VISION.md`, the module indexes in
`ARCHITECTURE.md`, and the patterns in `USAGE.md` under `./doc/<crate>/`.

## Layer map

```
foundation:   common-core, types
control:      fluent-wvr (+macros, testutil), fluent-concurrency, dag
durability:   db, vector-math/seam/search/sqlite/tantivy, rdf, knowledge
grounding:    concept, spacy-rs
judgment:     llm, fluent-onnx
serving:      router (+ coral-router bin), fluent-mcp, memory-plugin,
              wasm-plugin, wasm-llm-tools, fluent-egui, audio-pcm
```

Dependency direction is one-way, leaves first: control never imports
domain crates; judgment never imports serving crates; serving composes
everything below it. `common-core` imports no workspace crate at all.
Grounding has its own one-way chain: `types` ← `concept` ← `spacy-rs`
(`concept` never depends on `spacy-rs`; `spacy-rs` consumes the
`ConceptStore` trait read-only and defines no identity or store type
of its own). Syntax has one home: all RDF parsing flows through
`fluent-rdf`, including `concept`'s subclass-edge reader.

## Foundation

### `common-core` — zero-domain shared utilities
Generic plumbing needed by two or more crates: bounded get-or-load
caches with weighted-LRU eviction, keyed registries, jittered retry
with deadline math, the single sync→async bridge (`block_on` over a
shared multi-thread runtime), lock-free latency histograms, content
hashing/fingerprinting, calibration sweeps, JSON-RPC envelope, config
loading, atomic file writes. Reach for it when the second consumer of
a new helper appears — never speculatively, never for domain logic.
Composes into every layer; owns no async runtime, I/O driver, or model.

### `types` (`fluent-types`) — cross-crate identity vocabulary, nothing else
Content-addressed 64-bit `InterlinguaId` (16-bit namespace + 48-bit
truncated hash, constructors only — no raw forging),
`ConceptMetadata` with canonical-name disambiguation (first-wins
collision buckets), `NodeId`/`ContentNode`/`KnnHit`, and the
read/write `KnowledgeStore` trait. Single owner of each definition:
no second `InterlinguaId`, `ConceptMetadata`, or `KnowledgeStore`
exists anywhere else in `src/`. Use as the stable key wherever text,
knowledge, ledger, and routing must agree without translation.
Boundary: leaf-clean — no `fluent-wvr`, DB, `dag`, or domain imports.
Known pinned duplication: a private MurmurHash64A copy for lemma ids
so the leaf never depends upward on `spacy-rs`; the canonical public
hash lives in `spacy-rs/src/hash.rs`.

## Control plane

### `fluent-wvr` — uniform component interface
One compiler-checked face for heterogeneous units:
`WvrComponent = WvrFieldAccess + WvrDescribable + WvrWorkUnit +
Send + Sync`, with `WorkContext` (typed/structured/boundary/metadata
channels, atomic cancel flag), `OutputStore`, capability-gated effects
(`CURRENT_CAPS`), `WvrRuntime` seam, and combinators
(`ComponentAdapter`, `ComponentCascade`, `Instrumented`,
`MiddlewareChain`, `Pipeline`, `first_accept_in_order`). Field bounds
(`#[field(min, max)]`) are declared once on the member; accessors,
JSON-schema `describe()`, and validation gates derive from that
single source. Reach for it when units must be configured, validated,
described, ordered, and supervised uniformly across crates.
Never put `dyn` dispatch in a hot loop; never run I/O inside
`execute` (drivers live outside supervision).

### `fluent-wvr-macros` / `fluent-wvr-testutil` — derives and doubles
`FieldAccess`/`Describable` derives plus `impl_wvr_component!`
boilerplate elimination; hermetic test doubles for the control plane.
Consumed by every component author and test author respectively.

### `fluent-concurrency` — owned async execution
Structured concurrency over Tokio without reimplementing the
scheduler: `Scope` task trees with drain semantics, `SupervisedBatch`
(fail-closed, cancel-transitive-dependents, never silent restart),
bounded pools (`WorkerPool`, `ResultPool`, `PriorityResultPool`,
`Limiter` with fail-fast admission), credit backpressure
(`CreditFlow`, `CreditedFeedWorker`), `StreamAbort` sticky
cancellation, prod/test runtime seam. Reach for it for every spawned
task, pool, queue, and feed. Never builds per-call runtimes;
never holds `std::sync::Mutex` across `.await`.

### `dag` (`fluent-dag`) — pure ordering
Dependency graphs, transitive closure, four-stage provider narrowing,
`HierarchyIndex`, resumable `CheckpointedStepGraph`, and the
type-stated `ResolverAll`/`ResolverNarrow` over one Kahn-sort core.
Produces `ExecutionPlan`s; runs nothing. Reach for it to order work
(indicator kernels, pipeline stages, workflow steps) or answer
is-subclass queries. `tokio`-free and `wvr`-free by design: import
control-plane types from `fluent-wvr` directly.

## Durability

### `db` (`fluent-db`) — the only database owner
Connection lifecycle (single + pooled with RAII checkout), typed row
helpers over `OwnedValue`, schema migrations, TTL/FIFO caches,
durable outbox, embedding-cache DDL, one `DbError` taxonomy.
All SQL and all `rusqlite` contact live here. Capability-gated async
surface composes with `Scope`/`SupervisedBatch` caps.

### `vector-math` / `vector-seam` / `vector-search` / `vector-sqlite` / `vector-tantivy` — embedding and retrieval substrate
`vector-math`: distance/top-k primitives. `vector-seam`: provider
contract (`EmbeddingProvider`, batch shape, validation) shared by all
backends. `vector-search`: composable provider stack (local/remote/
GGUF/ONNX constructors live in `fluent-llm` as implementations),
content-hash `EmbeddingContentKey` (single home — `fluent-llm`
re-exports it), memory/SQLite/HNSW stores. `vector-sqlite` /
`vector-tantivy`: durable index backends. Reach for the seam to add a
backend, the stores to persist vectors, the math for ranking.

### `rdf` (`fluent-rdf`) — the only RDF syntax home
Lexer, parser, normalizer, N-Quads reader, blank-node hashing, and the
single source for `NS_RDF`/`NS_RDFS`/`NS_XSD`. Every Turtle/subclass
edge read anywhere else goes through this parser — `concept`'s
subclass-edge reader delegates to it rather than reimplementing it.
No store, no taxonomy, no resolution logic lives here.

### `knowledge` (`fluent-knowledge`) — content-node operations over the vocabulary
Read/write node operations, selectors, LOD policy, trigram/word
indexes, and query caching over `types` node shapes. Programs to the
`KnowledgeStore` trait defined in `types` (read/write) and the
read-only `ContentNodeStore` view defined in `concept` — it owns
neither trait, only their composition. Concrete stores live in
binaries/servers, never here.

## Grounding (language → meaning)

### `concept` (`fluent-concept`) — shared concept lookup, never text parsing
`ConceptStore` trait + `TaxonomyHierarchy` (DAG-backed ancestors /
is-subclass) + hermetic in-memory double, versioned YaGO loading with
boot reconciliation across the two durable homes, curie
normalization, plausibility scoring inputs, entity heuristics, binary
codec. Owns name→ID resolution; never tokenizes or parses sentences.
Boundary: depends on `types`, `dag`, `db`, `rdf` — never on
`spacy-rs` (only doc-links to its resolver). Resolution is consumed
read-only by `spacy-rs` through this trait; no caller reimplements it.
Never hand-rolls graph closures (composes `dag::HierarchyIndex`) or
RDF parsing (delegates to `fluent-rdf`).

### `spacy-rs` — deterministic NLP spine, read-only on concepts
Tokenizer → parser → frames → interlingua ids → routing signals:
exhaustive offset-exact tokenization, rule lemmatization, ArcEager
heuristic parsing with confidence, first-wins `StringStore`, frame
extraction with permanent/provisional keys, model-as-amendment-only
refinement through the same validation gate. Owns the text pipeline
and the pure hash→ID bridge (`InterlinguaResolver`); never defines
`InterlinguaId`, `ConceptMetadata`, or the `ConceptStore` trait —
those are imported read-only from `types` / `concept`.
Boundary: one `pub use fluent_concept::{...}` alias remains for
backward compatibility; new code imports those names from
`fluent_concept` directly. Reach for it for
anything already decided about text (boundaries, lemmas, structure,
stable ids); spend model calls only on flagged residue. Never
required: no model wired means the deterministic base stands.

## Judgment (models)

### `llm` (`fluent-llm`) — the single model home
One chat client (OpenAI-compatible, sync + async, streaming) over a
shared `Arc<ClientCore>` so chat and decide halves cannot drift; one
embedding story (local/remote backends, pinned catalog, response
cache); one decision stack (rule → cache → model → fallback ladder,
logprob decoding, `decide_bulk` fan-out with
`BulkPool`/`BulkAdmission`/`BulkCache`, `DecidePool`, breaker, audit);
one safety contract (localhost-only default, redaction hooks,
audit-only metadata, calibration corpora/canaries/shadow logs); one
artifact/residency story (pinned checksummed models, context/KV
management). Reach for it for every model call — never a second
client, transport, or decode path. Hermetic tests only; live
inference is `#[ignore]` + `live-ai`-gated.

### `fluent-onnx` — in-process ONNX fleet
Ort-free config/registry/schema plus `onnx`-gated loaders and
workers: causal-LM decode with grammar-constrained sampling, encoder /
two-tower / PII / ColBERT workers, session registry with
llama-fleet-parity residency. The router adapts its sessions into
`ChatBackend`s. Reach for it to serve ONNX models in-process;
validate configs without the `ort` dependency.

## Serving

### `router` (`fluent-router`) + `coral-router` bin — local-first control plane
One OpenAI-compatible endpoint (`:8079`) running an ordered stage
pipeline (deterministic pre-filter → NLP/overlay → classifier),
escalation ladder, and an owned `llama-server`-per-weights fleet with
residency management; condensed-context ledger with level-of-detail
views and bounded sessions. Stages are `Arc<dyn WvrComponent>`; the
server itself is a `WvrWorkUnit`. Reach for it to route requests
cheapest-safe-first and to own local inference. Never the llama.cpp
router mode; never frontier by default.

### `fluent-mcp` — federated knowledge serving
Taxonomy, `KnowledgeSource` trait, registry, single-path server,
strict JSON-RPC transport, pool fan-out with per-source budgets,
rank-space RRF merge (never raw-score comparison). Sources retrieve;
this crate routes and merges with provenance on every hit. Reach for
it to serve many knowledge bases behind one endpoint.

### `memory-plugin` — pluggable memory backends
`MemoryPlugin: WvrComponent + MemoryOps` backends (holographic,
hindsight graph, analyzers) behind a uniform registry the
orchestrator iterates without branching. Reach for it to add a memory
strategy; the orchestrator never learns implementation types.

### `wasm-plugin` / `wasm-llm-tools` — sandboxed behavior + tool judgment
`wasm-plugin`: content-identified, revision-safe, sandboxed WASM
execution (bounded fuel/time, no ambient authority, generational
replay). `wasm-llm-tools`: calibrated tool selection (fused
recall → agreeing procedures → single winner → sandboxed run with
audit). Reach for them to run untrusted logic safely and to let a
model choose tools without guessing.

### `fluent-egui` — schema-driven control pane
Every value a `WvrComponent`: editors render from `describe()`
schemas, compute rides DAG plans, concurrency rides supervision
waves, geometry stays headless-testable. Composes `egui` widgets,
never redefines them. Reach for it for terminals and control
surfaces; keep UI primitives in `egui`.

### `audio-pcm` — sample math
PCM conversion, WAV framing, RMS/downmix/fades. Leaf helpers for the
audio path; no policy, no I/O.

## Composing for overall function

A request's cheapest-safe path through the workspace:

1. **Shape** (`types` ← `concept` ← `spacy-rs`, data flowing
   text → ids → curies/hierarchy): text becomes stable
   ids; ids ground to curies and hierarchy. Definitions stay where
   they are owned — ids in `types`, resolution in `concept`,
   pipelines in `spacy-rs`.
2. **Order** (`dag`): capabilities resolve to providers; steps sort
   to an `ExecutionPlan`.
3. **Control** (`fluent-wvr`): units validate, configure, and describe
   themselves; supervision owns retry/timeout/cancel.
4. **Execute** (`fluent-concurrency`): scopes own tasks; pools bound
   work; credit gates producers; aborts free slots.
5. **Judge** (`fluent-llm`): rules and caches answer first; the model
   sees only calibrated residue, fail-closed.
6. **Remember** (`db`, `vector-*`, `knowledge`, `memory-plugin`):
   rows, vectors, nodes, and artifacts persist under one error
   taxonomy each, keyed by the same ids from step 1.
7. **Serve** (`router`, `fluent-mcp`, `wasm-*`, `fluent-egui`):
   endpoints, fleets, registries, sandboxes, and panes compose steps
   1–6 without reimplementing them.

When adding capability, put it in exactly one home crate and compose
it elsewhere: new shared plumbing → `common-core` (second consumer
moves, never copies); new control combinator → `fluent-wvr`; new
execution shape → `fluent-concurrency`; new ordering → `dag`; new
model behavior → `fluent-llm`. No second cache, retry, registry,
bridge, ladder, resolver, or transport anywhere.
