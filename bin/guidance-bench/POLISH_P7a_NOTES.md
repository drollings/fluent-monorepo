# Polish P7a log — score typing (shipped, representation-only)

Date: 2026-09-11. The M5 stance ("composites are ordinals, never
magnitudes") previously lived in prose; it now lives in the compiler.

## What changed

- New `RrfScore(pub f64)` in `zg_types.rs`: derived `PartialOrd`
  (delegates to `f64::partial_cmp` — today's NaN-tolerant ordering,
  unchanged), transparent serde (still a JSON number on the wire),
  `new` (explicit wrap) + `value` (lossy-display read). No
  `Add`/`Sub`/`Mul`/`Div`/`Sum`, no `Display` — composites never
  combine and never render except through the documented lossy exit.
- Retagged the full fused chain (one value flowing kernel →
  candidate → hit → traces, zero conversions): `RecallCandidate.score`,
  `SearchHit.score`, `SearchStageTrace.score`, `StageTrace.score`
  (synthesize). Raw family untouched (`RecallEvidence`,
  `SearchRecallTrace`, `SearchHitEvidence`, `StorageHit`,
  `StageRecall` stay bare `f64` — the distinction reads off the types).
- Kernel boundary (`fuse_candidates`) is the single sanctioned wrap;
  display exits (CLI table, MCP text, trace `{:.6}`) go through
  `.value()`; `ExplainRow.score` stays `f64` as the render DTO with
  its stale "magnitude" doc corrected to ordinal + lossy.
- The compiler caught one live violation of the stance during the
  retag: the L4 rerank's `candidate.score + boost` (fused composite
  plus structural constants, E0369). Left behavior-identical via an
  explicit `.value()` local ordering key that is sorted and never
  stored back (one-line comment marks it) — killing L4 arithmetic
  would be a quality-gated change, not a representation refactor.

## Tests

- Red was the compiler: 5 lib waves + bin + 6 test targets enumerated
  every construction, display, and arithmetic site; each fixed with
  an explicit wrap or `.value()`. Fixture helpers keep raw `f64`
  params and wrap at the struct literal (mirrors the kernel boundary).
- Firewall demonstrated both directions on a scratch test (removed
  after): raw `f64` into a composite position → E0308; `RrfScore +
  f64` → E0369 (also observed live at the L4 site).
- New pins (`query_fusion.rs`): ordering passthrough, `value` read,
  transparent-serde round-trip (byte-identical JSON number).
- Existing suite (incl. the bit-exact kernel pin and the
  two-mid-ranks boundary pin, now via `.value()`) green unchanged.

## Gate

- 41 suites exit 0, clippy clean, lint-live-ai clean.
- Full C-phase matrix (11 queries × 5 vs `results.m5base.jsonl`):
  drecall 0.000 and no rank flips on all cells; ordered file-sets
  byte-identical 11/11 ×5 (F2/S1 tails included — clean indexes).
  Representation-only, proven.
