# fluent-wasm-plugin — Vision

*What this crate is for and what finished looks like. What is landed today
lives in `ARCHITECTURE.md`.*

## Mission

Small, untrusted programs should be first-class participants in this
workspace: composable, revisable while running, and cheap to try. This crate
exists so that a piece of behavior packaged as WebAssembly can be loaded,
wired together with others, replaced, and re-wired — all while the system
around it keeps running and every change remains attributable to the exact
bytes that produced it.

## Goals

- **Behavior by reference, not by location.** A plugin is identified by
  what it *is*, never by where it was found. Fetching the same behavior
  twice yields the same plugin; changing the behavior yields a new one.
  Stale code is never served by accident.
- **Revision without restart.** Wiring, membership, and implementation can
  change at runtime. Work already in flight finishes on the wiring it
  started with; new work picks up the new wiring. There is no flag day, no
  drain-the-world restart, no moment where half the system sees one graph
  and half sees another.
- **Sandboxed by default.** Plugins run isolated with bounded fuel, bounded
  time, and no ambient authority. A misbehaving or merely slow plugin fails
  loudly and locally — it never takes down its neighbors, and it never
  silently produces nothing.
- **Evolution-ready.** The same properties that make live revision safe —
  content identity, generation history, reproducible execution — make the
  workspace a suitable substrate for processes that rewrite behavior
  itself: scripted self-modification today, evolutionary search tomorrow.
  Every generation is inspectable after the fact.
- **Boring wire format.** What crosses a boundary is versioned,
  self-describing, and verified before it is trusted. Corrupt, truncated,
  or future-versioned data is rejected with a reason, never coerced into a
  plausible-looking answer.

## End-to-end capabilities

- Load a plugin once and share it by what it contains, across any number
  of call sites and processes that agree on the bytes.
- Assemble plugins into directed workflows where each step declares what
  it needs and what it provides, and the order of execution follows from
  those declarations.
- Revise a live workflow — swap an implementation, add or remove a step,
  rewire a dependency — and have the change apply cleanly to new work
  while in-flight work is unaffected.
- Replay any past generation exactly: the same wiring plus the same bytes
  produces the same behavior, so experiments, audits, and rollbacks are
  a matter of naming a generation, not reconstructing history.
- Run untrusted third-party logic with the same confidence as first-party
  code, because the sandbox, not the author, is the trust boundary.

## What this project deliberately is not

- Not a model selector, router, or policy engine; it executes behavior that
  other layers choose.
- Not a second module system or package manager; it does not resolve,
  version, or distribute plugin code, it only identifies and runs what it
  is given.
- Not a persistence layer; lineage records what ran, durable memory of
  results belongs to the stores that keep them.
- Not a replacement for review: running unknown code safely is not the
  same as trusting it, and the audit trail exists so someone can check.

## Success looks like

A developer swaps a plugin implementation mid-session and nothing breaks,
nothing serves stale logic, and the change is one line in a log. An agent
tries a hundred variants of a workflow and every one is reproducible from
its generation record. A dropped connection, a corrupt payload, or a
runaway plugin produces a legible error at the boundary where it happened
— never a silent empty result three layers up.
