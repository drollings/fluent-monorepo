# Polish P5 log — deferred endpoint wiring (MCP explain context, structure)

Date: 2026-09-11. Depends on the shared recall assembly (P2, present)
and the context budget/rules (P4's reorder was NOT calibrated and stays
out of the tree — see the P4 record — so MCP reuses the stable builder
with the pinned budget of 12; no new heuristic anywhere here, the flag
is explicit user intent).

## P5a — MCP `context` flag (shipped)

- Request flag `context` (boolean, default off — backward compatible
  by default), parsed in `parse_explain_params`, documented as an
  additive `inputSchema` property.
- When on: anchors from the merged hits → the shared hydration helper
  (third caller — CLI explain and sync propagation are the first two)
  → depth-1 expansion → the shared context builder with the pinned
  budget → a separate `context` array in the result beside — never
  inside — the hits payload (provenance lines verbatim, the CLI-tested
  format). No fabricated hits, no renderer fork (`render_explain`
  untouched), no score invention (lines carry no scores). Hydration
  failure or an unconfigured workspace degrades to no lines.
- When off: the result object is constructed exactly as before —
  no `context` key at all.

Tests (red-first, all green):

- Unit: `context` defaults off, parses on/off (`mcp_explain.rs`).
- Unit: the shared assembly degrades to no lines without anchors
  (`search_cmd.rs`, in-memory DB).
- Golden e2e (`mcp_contract.rs`, hermetic two-file import fixture):
  flag-unset vs flag-false responses have identical result objects
  with no `context` key (the compat proof); flag-true keeps the hits
  `content` untouched and its `context` array equals the CLI
  `explain` context section for the same query/db line-for-line
  (the shared-builder proof).
- Contract suite (7 tests) green; CLI drift check: CQ1/CQ2/CQ3
  explain output byte-identical before/after refactoring the CLI
  onto the shared assembly (table bytes AND context lines).

DRY removed: the Fuse-context assembly (anchors + hydrate + expand
+ table-dedup + capped build) lived inline in the CLI command; both
the CLI and the MCP tool now enter `context_lines_for_hits` in
`search.rs`. One recall assembly (P2), one hydration helper, one
context builder.

## P5b — structure decision (documented out of scope, no code)

`structure::generate` renders git-tracked files as a tree. It takes
no query and consumes no recall output — there are no anchors. Wiring
neighborhoods into it would require inventing anchor parameters
(`files[]`), i.e. a recall query interface on a non-recall command,
plus a second neighborhood renderer beside the shared builder the
CLI and MCP already compose — the exact second-rendering-path
failure this milestone was designed to prevent. Feasibility was never
in doubt (depth-1 expansion over file anchors is proven); ownership
is the reason, so no prototype was built: a prototype would prove
only what is already proven. Consumers needing neighborhoods use
CLI `explain` or MCP `guidance_explain` with `context: true`.
No structure response shape changes; no contract test changes needed
(the existing suite pins no neighborhood behavior because there is
none). If a future consumer needs tree-anchored neighborhoods with
sign-off, the shared assembly is the entry point — not a fork.
