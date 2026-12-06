# fluent-dag — Dependency Graph & DAG-driven Workflows

`fluent-dag` (`src/dag/`) provides the canonical dependency-tracking
primitive for the workspace. Never re-implement graph algorithms: always
compose `DependencyGraph<K>`. Contract: `doc/dag/VISION.md`.

## Core primitive: `DependencyGraph<K>`

`fluent_dag::dep_graph::{DependencyGraph, GraphError}`. A generic,
cycle-resilient directed graph where `K: Eq + Hash + Clone`. Every edge
is `(dependent ← dependency)` — the node provides an asset, and other
nodes depend on that asset. Readiness and ordering methods add
`Debug` (`register`, `dependents_of`) or `Ord + Debug` (`topo_sort`,
`topo_sort_from`) bounds per method.

```rust
impl<K: Eq + Hash + Clone> DependencyGraph<K> {
    pub fn new() -> Self;
    pub fn register(&mut self, node: &K, deps: &[K], provides: &[K])
        -> Result<(), GraphError>
    where K: Debug;
    pub fn contains(&self, node: &K) -> bool;
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn nodes(&self) -> &[K];

    // Graph query — node-specific
    pub fn deps_of(&self, node: &K) -> Option<&[K]>;
    pub fn provides_of(&self, node: &K) -> Option<&[K]>;

    // Readiness — satisfied is the set of assets already provided
    pub fn is_ready(&self, node: &K, satisfied: &HashSet<K>) -> bool;
    pub fn ready_nodes(&self, satisfied: &HashSet<K>) -> Vec<K>;

    // Transitive dependents — DFS with cycle detection
    pub fn dependents_of(&self, node: &K) -> Vec<K>
    where K: Debug;

    // Assets depended on but provided by no registered node
    pub fn unresolved_deps(&self) -> Vec<K>;

    // Ordering
    pub fn topo_sort(&self) -> Result<Vec<K>, GraphError>
    where K: Ord + Debug;
    pub fn topo_sort_from(&self, roots: &[K]) -> Result<Vec<K>, GraphError>
    where K: Ord + Debug;
}
```

Cycle handling: `dependents_of` uses cycle-resilient DFS — back-edges
into the active path emit a `tracing::warn!` and return the partial
result rather than looping indefinitely. `topo_sort` returns
`Err(GraphError::CircularDependency(..))` on cycles.

```rust
use fluent_dag::dep_graph::DependencyGraph;
use std::collections::HashSet;

let mut graph = DependencyGraph::new();
graph.register(&"parse", &["input.file"], &["parse.output"])?;
graph.register(&"validate", &["parse.output"], &["validate.output"])?;

let satisfied: HashSet<&str> = ["input.file"].into_iter().collect();
assert!(graph.is_ready(&"parse", &satisfied));       // deps satisfied
assert!(!graph.is_ready(&"validate", &satisfied));   // parse.output not yet satisfied

for node in graph.topo_sort()? {
    println!("{node}");
}
```

## `CheckpointedStepGraph<K, S>` — checkpointed step tracking

`fluent_dag::checkpointed::CheckpointedStepGraph`. The canonical
step-DAG primitive with checkpoint/rewind bookkeeping. Composes
`DependencyGraph<K>` and adds the checkpoint state it deliberately
does not track: the insertion-order step list, each step's owned `S`
state, a single rewind marker, and which steps have completed.

```rust
impl<K: Eq + Hash + Clone + Debug, S> CheckpointedStepGraph<K, S> {
    pub fn new() -> Self;
    pub fn add_step(&mut self, key: K, deps: &[K], state: S) -> Result<(), GraphError>;
    pub fn checkpoint(&mut self, name: K) -> Result<(), GraphError>;
    pub fn complete(&mut self, key: &K);
    pub fn is_ready(&self, key: &K) -> bool;
    pub fn ready_steps(&self) -> Vec<K>;
    pub fn cancel_dependents(&self, key: &K) -> Vec<K>;
    pub fn rewind_to(&mut self, name: &K) -> Result<Vec<K>, GraphError>;
    pub fn status(&self, key: &K) -> Option<&S>;
    pub fn state_mut(&mut self, key: &K) -> Option<&mut S>;
    pub fn is_completed(&self, key: &K) -> bool;
    pub fn is_checkpoint(&self, key: &K) -> bool;
    pub fn step_ids(&self) -> &[K];
    pub fn step_count(&self) -> usize;
    pub fn completed_count(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn graph(&self) -> &DependencyGraph<K>;
}
```

`rewind_to(name)` returns the named checkpoint itself plus the steps
after it (checkpoint-inclusive suffix to re-run), clears the
checkpoint, and un-completes them; the consumer owns any status
resets.

## When to compose it

Any new dependency-tracking workflow — session step DAGs, build-target
graphs, pipeline stage ordering, task-supervision cancellation trees —
MUST compose `DependencyGraph<K>` rather than re-implementing graph
algorithms (topo sort, transitive DFS, cycle detection).

## Capability resolution (for LLM workflow orchestration)

The resolver (`src/dag/src/resolver.rs`) extends classic build-graph
semantics with **provider-selection policies** so the same algorithm
handles both compilation DAGs and LLM workflow capabilities.

| `ProviderSelection` | Semantics | Use case |
|---|---|---|
| `All` (default) | Include every provider of every capability | Build graphs, data pipelines where all outputs are needed |
| `NarrowOne` | Pick exactly one provider per contested capability | LLM tool selection, agent orchestration, capability graphs |

`NarrowOne` requires a `CapabilityInterner` (from
`common_core::interner`) that interns capability name strings to
stable bit indices. Targets store `depends` and `provides` as `BitVec`
sets for O(1) membership checks. When multiple targets claim the same
capability, the narrowing pipeline applies essential → strict
satisfaction → locality → no-dep stages, stopping as soon as one
remains; otherwise it returns
`ResolverError::AmbiguousDependency { name, candidates }`.

Once a provider loses narrowing for a capability, its target bit-index
enters a global `rejected` set — a narrowing loser cannot re-enter the
plan through a different dependency path. Rejection is
capability-specific, not a global ban: a target that is independently
required — named explicitly as a seed or the sole provider of another
capability — still runs for those reasons, but the recorded winning edge
is the only edge its lost capability contributes to the final order. A
losing edge can neither reorder the plan nor manufacture a cycle, because
`plan_from_set` orders by the recorded `(consumer, capability) → provider`
bindings (single-provider, implicit-name, and narrowing wins alike) and
only falls back to provider matching for never-contested dependencies.

`resolver::resolve(target_names)` returns `ExecutionPlan { order,
target_names }` — a topologically-sorted list. Run the plan in
`plan.order` (sequentially, or as a supervision `SupervisedBatch`
that runs independent waves concurrently with a caller-provided
`WvrWorkUnit` per target).

Error types (`fluent_dag::error::ResolverError`): `MissingDependency(String)`,
`AmbiguousDependency { name, candidates }`, `TargetNotFound(String)`,
`CircularDependency`.
