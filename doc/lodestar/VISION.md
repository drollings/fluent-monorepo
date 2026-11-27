# lodestar — Vision

> Status: implemented through the comment fix-loop. This file states
> the goals and externally visible behavior — what `lodestar` is, what
> it promises, what it refuses, and what it costs. Which file owns
> what and how the planes compose live in `ARCHITECTURE.md`.

**A monorepo-native best-of-breed code intelligence engine: exact
answers from a local mirror, honest abstention over junk, and
maintenance loops that stay separate from reads by construction —
with model judgment only where judgment belongs, measured before it
is trusted.**

`lodestar` is the fast local memory an AI orchestrator consults
before and between spending inference. It owns one store (SQLite
beside the tree, never twins), one lexical index (FTS5, exactly one —
the loser of the bake-off was deleted), one ordered recall ladder,
one relevance gate with one policy home, and two fix loops that never
run inside sync or query. It is Rust-only: the terminal (JSONL
machine contracts) is the only frontend, and the OpenAI-compatible
endpoint is the only inference backend. Transports stay as-is.

## Goals

Three goals, in priority order. Every release is judged by them.

### 1. High accuracy, honestly reported

Navigation answers must be correct, cited, and qualified. Every
claimed edge hash-verifies against live bytes at render, so a wrong
excerpt is structurally impossible and a stale one is labelled, never
hidden. No model acts uncalibrated: intent routing steered only after
a blind set, gate floors were confirmed (not tuned) on real
retrieval, and detector/model verdicts earned persistence through
pre-registered bars. Where partial goldens cap golden-only counting,
the bar re-derivation is recorded with ceiling evidence — the battery
score moves by mechanism, never by goalpost.

### 2. Silence over junk

An unanswerable question returns an abstention with named reasons
(attempted rungs, gate cause), never a low-similarity guess. Controls
abstain at 13/13 with a kill rule on any flip; near-miss controls are
reported alongside the bars. Disambiguation lists collisions instead
of guessing top-1; unknown names serve empty.

### 3. Reads never mutate

Sync ingests, gates, purges, and stamps — bytes never edited. Query
reads facts — fixes never attached. Fix loops (`fix` for
format/lint/clippy waves, `fix-comments` for mechanical comment
classes) are standalone commands with journaled receipts and revert
records, converging to zero edits. A missing toolchain is a pointer
(`re-run once the toolchain returns`), never a stall.

## Guarantees

Checkable properties, not aspirations. Each is verified by gates.

- **One store, one index, one fusion kernel.** Facts flow forward
  (extract → resolve → index → recall → gate → answer), never
  re-derived downstream. No second RRF, no second gate, no second
  writer path.
- **Every cited excerpt hash-verified against live bytes** at answer
  time; changed source always wins over stored summaries.
- **Controls abstain, junk never serves.** Strict surfaces refuse
  with reasons; the semantic floor stays keep-all until a battery
  derives it (deriving one now would be theater).
- **Complete implies verified, converged implies zero.** Receipts a
  verifier can check; converged passes reprocess nothing and rewrite
  identical bytes never.
- **Every fix-loop edit is journaled and reversible**, with
  pre/post hashes and line-grade pre-images for comment repairs. A
  killed run resumes without redoing finished work; a human edit is
  never overwritten.
- **Scores are earned, never assumed.** Model verdicts persist only
  after calibration bars pass, hash-keyed beside (never inside) the
  index; rule verdicts stay unpersisted and recompute live.
- **Frozen goldens; at most one scored run per milestone per lane.**
  Sub-0.05 battery deltas are noise (MDE 0.05), never claims. One
  mechanism per change; killed work reverts byte-clean with a
  post-mortem.
- **Hermetic tests never dial a real endpoint.** Live-inference tests
  stay `#[ignore]`d and run only through the live gate.

## Refusals

Hard refusals, compiled in — no policy loosens them. `lodestar`
will not edit tests, string literals, or markdown to satisfy a gate;
touch build and toolchain configuration; add suppressions or
placeholder code; use the network outside the configured model
endpoints; write outside its own state dir plus the permitted byte
ranges; act on an uncalibrated model verdict; run workspace-wide
gates inside a loop; run inference in any default path; enable a
local-inference backend (feature-gated off, boundary-pinned by
test); or commit.

Human prose is not negotiable, with exactly one carved-out
exception: whole-doc machine placeholders (the closed template
heads) regenerate as symbol-grounded stubs, and dead doc tokens
propagate along proven rename mappings — both with receipts, both
revertible. Everything else yields drafts-for-review, never
auto-edits. A conflicting model verdict degrades any auto-apply to
a draft: tiers never overrule each other silently.

## Cost and limits

Measured, not claimed: bulk ingest ~88 ms fresh on a 650-file
corpus (~3 ms converged resync, release bench; RSS ~28 MiB);
parser throughput ~43–61k symbols/s; query-time IDF-class work in
single-digit milliseconds; per-query phase ledgers on one code
path (stdout byte-identical with `--profile`). One-shot `search`
paid a cold rule-engine build per invocation (~655 ms of ~658 ms
on the profiled fixture) — the timed split was regex compiles
~141 ms plus exception registration ~500 ms, now persisted as
canonical frozen tables (`nlp-tables.bin`, 173 KB, verify-by-hash):
861 ms cold (build+save) → 223 ms warmed, a 74% cut with
blind-set parity at 100% — logged with the rule that no
optimization lands without a profile showing movement.

Known limits, published with answers they touch: no ANN overlay
(the graph question reopened on measured 100k-scale failure, not
pre-decided); cross-language identity deferred past same-name
holds; docstring quote-block surgery deferred to drafts; the vector
rung serves nothing without serving-time query vectors; tail
classes trail with the separating signal now characterized, not
found — literal use-sites demote under definition-promotion and
per-file caps (duplicate route plus diversity cap reverted
byte-clean after measured regression on frozen batteries), and a
call-membership-scoped route plus graph-vote fusion reordered
relational near-ties symmetrically with no recall lift (reverted
byte-clean); near-miss silence on serving paths is 0/13 frozen
plausibles with probe gibberish 6/6 silent — a shadow
subject-naming meter separates structural naming from
appendage grounding (kept junk names nothing, goldens name) and
would silence 10/13, but occurrence queries flip with it, so the
honest-abstention gate stays shadow and served silence is
unchanged. The scoring judge is pinned via the shared config
(decision role), with drift-case agreement at 0.8 (doc-only 0.2;
Brier 0.242 reported per the decision-API contract); verbose
judgments and offline temperature refits remain open.
