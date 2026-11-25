# fluent-mcp — Usage

Idiomatic patterns for the federated server. Contract:
`./VISION.md`; module index: `./ARCHITECTURE.md`.

## Registering a source

```rust
use fluent_mcp::registry::SourceRegistry;
use fluent_mcp::source::InMemorySource;
use fluent_mcp::taxonomy::{NodeId, SourceDescriptor};
use std::sync::Arc;

let descriptor = SourceDescriptor::new(
    NodeId::new("rust-monorepo"),
    "src",
    vec!["code".to_string()],
)?
.with_languages(vec!["rust".to_string()]);
let registry = SourceRegistry::new();
registry.register(Arc::new(InMemorySource::new(descriptor, vec![])))?;
// Duplicate node ids fail closed (fix the config, no crash):
assert!(registry.register(Arc::new(InMemorySource::new(
    SourceDescriptor::new(NodeId::new("rust-monorepo"), "src", vec!["code".to_string()])?,
    vec![],
))).is_err());
```

## Asking one source, checking scope first

```rust
use fluent_mcp::taxonomy::Scope;
// Explicit scope wins; default to the current node, never all nodes
// by accident.
let scope = Scope::subtree(NodeId::new("rust-monorepo"), "src/guidance");
assert!(scope.covers(&NodeId::new("rust-monorepo"), "src/guidance/src/lib.rs"));
```

## Fanning out and merging

```rust
use fluent_mcp::fanout::{FanoutBudgets, fan_out};
use fluent_mcp::merge::{abstained_nodes, merge};
// One query, every in-scope source, node-id order; emptied sources
// ride along as marked abstentions, never silence.
let outcomes = fan_out(&registry, &Scope::all(), "where is retry math?", &FanoutBudgets::default()).await?;
// Rank-space RRF over positions (never raw scores) times the
// node-proximity prior; the flat prior (&|_| 1.0) is the control arm.
let hits = merge(&outcomes, &NodeId::new("rust-monorepo"), &[]);
let abstained = abstained_nodes(&outcomes);
```

## Serving through one server

```rust
use fluent_mcp::server::Server;
// One registry, one budget set, one fan-out + merge path. Single-node
// serving is the one-source case, never a second shape.
let server = Server::new();
server.register(node_source)?;
let outcomes = server.search("q", &Scope::all()).await?;
let merged = server.search_merged("q", &Scope::all(), &NodeId::new("rust-monorepo"), &[]).await?;
let listed = server.describe();
```

## Serving stdio

```rust
use common_core::jsonrpc::JsonRpcHandler; // shared serve loop
use fluent_mcp::transport::MethodDispatcher;
// Handlers are pure functions over params; transport never
// interprets domain payloads.
// dispatcher.register("tools/list", |_params| serde_json::json!([]));
// common_core::jsonrpc::serve_stdio(&dispatcher)?; // one loop, shared home
```

## Rules

- Never import `guidance`, `router`, or any domain crate here —
  the boundary test fails the build. The guidance adapter lives in
  the guidance tree. `common-core` is foundation
  (envelope, locks, ordering — M15 amendment, explicitly named);
  the domain-crate ban stands.
- Never merge by raw score (rank-space RRF in M5, never a second
  kernel).
- Never a single-implementation `dyn`: every new trait ships with
  two implementations or it does not ship.
- `?` on `Result`, never `unwrap`, outside tests.
