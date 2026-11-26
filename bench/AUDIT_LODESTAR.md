# AUDIT — `lodestar` M0–M20 (adversarial review, 2026-11-26)

Append-only. Commands quoted with outputs. No milestone work started;
fixes below are wiring/measurement/proven-bugs only.

## 1. Top-line

Measured retrieval quality is nonzero but small: overall nDCG 0.1940
(post-fix; stub measured 0.0677), serving 192/192 queries with control
abstain 0.0. Only the literal class works (0.379); identifier 0.164,
relational 0.025, concept 0.012, doc-prose 0.0. Guidance on the same
battery scores 0.6427. Every battery/scorecard green through M20
measured the M1 stub (`{"stages":[]}`), not the pipeline — the greens
were vacuous as capability claims. Two proven bugs were fixed during
the audit (gate whole-vs-split grounding; symlink/index escapes);
everything else is reported, not changed.

## 2. Findings

ID | claim | evidence (command + output) | severity | verdict
F01 | `search`/`search-batch` score the pipeline | `render_search(_query,_limit)` returned `"{\"stages\":[]}"` unconditionally; live run `search "alpha" ... → {"stages":[]} exit=0` | critical | CONFIRMED BUG (fixed: wired recall→gate→stages; contract pinned: missing db → empty envelope, existing tests green)
F02 | battery 0.0677 measures retrieval | stub serves 0/192; wired serves 189/192 at nDCG 0.1713; post-gate-fix 192/192 at 0.1940 | critical | VACUOUS (all "0 moves" M1/M11/M19/M20 measured the stub)
F03 | gate grounds exact hits | probe: `rung=Some(Precise) hits=1 ... kept=0 dropped=1`; `expanded_terms("apply_scope_prior")=["apply_scope_prior"]` vs content tokens `{"apply","scope","prior"}` — disjoint | high | CONFIRMED BUG (fixed in `matched_term_count`: atom comparison; pinned by failing-then-green gate test; `search "apply_scope_prior"` now returns `fusion.rs` top-1)
F04 | explain proves the gate works | `explain_value` re-queries `verbs::symbol` on Precise, ignoring `kept` — worked despite the gate, not because of it | medium | CONFIRMED (masking path; left as-is, noted)
F05 | 13/13 controls abstain; serve-precision 1.000 | abstain-stub scorecard: `exit 0`, `controls.abstain_rate 1.0 → pass`; real retrieval: 0.077 pre-fix, **0.0** post-fix (`exit 2`); negative-class nDCG is 1.0 by construction (`relevant.is_empty() → all 1.0` in `guidance-bench/src/metrics.rs`) | high | VACUOUS (calibration measured the stub; every accuracy floor has baseline 0.0, so any stub passes — random stub fails only on controls)
F06 | latency ratchet guards serving cost | probe measures `current_exe` startup (2.9ms), not the scored binary; no timing asserts exist in `make lodestar-test` (only count asserts; benches assert counts) | low | VACUOUS-AS-MEASURED (nothing to move; ratchet must be re-pointed at the scored path during recalibration)
F07 | guidance 0.6324 reproduces | `run-live --search-bin target/debug/guidance` on lodestar battery: `n=192 ndcg=0.6427` | fine | FINE (caveat: its db is the stale pre-lodestar index — fewer distractors; fair comparison needs a re-index, not done unasked)
F08 | battery uncontaminated | 190 lodestar paths served across 131/192 queries; 0 goldens list lodestar paths (frozen pre-lodestar) | medium | CONFIRMED DRIFT (distractor mass grew; ground truth intact — scores comparable with the caveat, not void)
F09 | hygiene exemptions leak | probe root: 5 plants, `hygiene.leaks = 1` and the 1 is `victim.rs carries "ident-001"`; self-quote/literal/cfg(test)/tests-dir plants all exempt | fine | FINE
F10 | M8 "µs scans, no bottleneck" | temp probe (deleted after): dim 384 — `p50=417ms@10k, 1050ms@25k, 1263ms@30k`, hard failure at 100k (`too many SQL variables` from the verify-by-hash IN query); current corpus already holds 21,955 fragments | high | VACUOUS BAR (graph-unbought decision must be re-taken on these numbers)
F11 | bulk bars catch 3.2x cost creep | 88.3ms (M6) → 177.64 (M7) → 282.91 (M13), bar static at 353.1 (4x day-one headroom); no re-baselining logged | medium | CONFIRMED (bar too lax to trip; cumulative +220%)
F12 | intent 1.000/1.000, 0 held-out misroutes | n=7 held-out → rule-of-three 95% upper bound ≈43% misroute; tune+held-out same-author with the rule table in view | medium | VACUOUS-AS-STATED (layer advisory-only is the honest part; CIs were never reported)
F13 | xlang identity works with no code | fixture tests pass on same-name identity — true because no partitioning exists, so the test cannot fail | low | DONE-REDUCED (trivial part) / DEFERRED (fuzzy, correctly)
F14 | M18 serving bounded by construction | budget/contract tests use stub sources; federation merge unwired (already admitted); verbs+matrices real (served live during audit) | medium | DONE-REDUCED
F15 | call-graph edges precise | 34/35 hand-labeled facts pass (14/14 sites, 7/8 defs — macro-generated defs invisible); same-name methods conflate (2 candidates, no receiver typing — by design); hub `new` = 13,528 sites/419 defs, served truncated unranked | medium | CONFIRMED LIMIT (precision on attribution, not on site recording; hub impact answers are noise)
F16 | incremental resolution, no ghosts | add-def sync: `changed:1, unchanged:1`, edge resolvable; rename: old def purged, call site dangling-visible, `deleted:0` rows preserved | fine | FINE
F17 | partial parses stable | broken-region call sites flap present→absent→present (`callers(helper)` 1→0→1); defs survive via error recovery; converged resync byte-identical manifest | medium | CONFIRMED (watch mid-edit flaps caller edges; no ghosts)
F18 | concurrent syncs diverge | 170+ concurrent different-edit syncs + 20 kills + continuous-writer chaos: all 4 per-sync stores agree pre- and post-converge; writers serialize on sqlite's write lock (5s busy-timeout, `db/src/sqlite.rs`); slow-build concurrency fails loud, watch retries | low | NO BUG DEMONSTRATED (no cross-store lock exists — true — but the tx-held build + staleness re-derivation protocol compensates at this scale)
F19 | FTS columns all earn weight | `doc` 0/21955 non-empty, `cjk` 32/21955; bodies indexed (full function text verified); 10/10 body-only queries hit | medium | CONFIRMED (doc/cjk weights are dead; literal class 1.0 rides content_text alone)
F20 | ladder tries vector when precise is junk | gate runs ONCE post-fusion (code-proven); ladder commits to first non-empty UNGATED rung — pre-fix exact queries demonstrated starvation (`attempted=[Precise]`, empty); post-fix the starvation moved to phrase-flood junk passing the floor-1 gate (12–13/13 controls served) | high | CONFIRMED DESIGN LIMIT (needs rung/gate doctrine rework, not a patch)
F21 | AND-first + OR fallback sound | `retrieve.rs` contains 0×"defined" → AND empties → OR flood; `go/resolution.rs` (0×"retrieve", 8×"defined", 112×"symbol", 2146 lines) wins on tf mass; NL identifiers 0.00 on codanna, concepts 0.00 | high | CONFIRMED (floor=1 on 3-token queries cannot survive OR-flood; M12/M16 rework item)
F22 | serving binary cannot write source | no fix/wave/journal modules exist; MCP tools read-only (`open_readonly`); no `write_atomic`/`Command` in bin serve path | fine | FINE
F23 | `verify_file` contained | symlink `evil.rs → /etc/hostname` was hashed into the manifest (size 8) and served Fresh when hashes aligned; `..` paths untested-before | high | CONFIRMED BUG (fixed: select skips symlinks loudly — `files_seen:1 + warning`, manifest clean; `verify_file` canonicalize+starts_with containment, escapes → Stale; pinned by 3 failing-then-green tests; exposed a latent short-circuit where ANY warning aborted the whole sync — fixed to files-empty-only)
F24 | prompt injection via docs | doc column empty (F19) and citations carry name/path/line/freshness only — no doc text is served anywhere; MCP signature = first file line (could be a comment, undelimited) | low | FINE (surface ≈ file paths/names; first-line-as-signature is unquoted data — noted, not fixed: no instruction boundary exists in any code-search tool)
F25 | codanna 6s is like-for-like | codanna defaults embed via `AllMiniLML6V2` (cached ONNX, 3 threads) over doc comments; its tree has no bulk-index bench — 6s provenance (corpus? inclusions?) undocumented in-tree | medium | NOT LIKE-FOR-LIKE (footnote the comparison; lodestar 72s/1596 files = parse+FTS+manifests, no embeddings, ~45ms/file serial)
F26 | `-0.00` nDCG on empty retrieval | `py-rel-005 ndcg=-0.00 top1=None` | cosmetic | CONFIRMED (negative-zero artifact in scoring display; value equals 0.0)
F27 | fluent-* weight | common-core/wvr/concurrency/dag/db/search-vector/vector-math/spacy/mcp: reuse verified by grep counts; fluent-llm: 0 refs, not a dep (name-drop only); fluent-egui pulls egui+epaint+fonts (≈dozens of crates, `cargo tree` 256 unique) for one headless `use` | medium | MOSTLY WORTH IT except fluent-egui packaging (propose splitting headless plan/feed/dialog from paint emitters)

## 3. Metrics recomputed (stub → wired → fixed)

overall nDCG: 0.0677 → 0.1713 → **0.1940**; served: 0/192 → 189/192 → **192/192**;
control abstain: 1.0 → 0.077 → **0.0**; identifier 0.0 → 0.0935 → **0.1640**;
literal 0.0 → 0.3786 → **0.3786**; relational 0.0 → 0.0253 → **0.0253**;
concept 0.0116; doc-prose 0.0; negative 1.0 (void). M8 scan: "µs" →
417ms@10k / 1.05s@25k / 1.26s@30k / hard-fail@100k. Bulk: 88.3 → **282.9ms**.
D1 ingest: monorepo 1596 files 75.7s/115MB; codanna 498 files 20.0s/53MB,
resync 0.10s; ck 47 files 3.36s/29MB; polybot 26 files 0.99s/22MB;
query p50 ≈5ms (spawn+open dominated). D4 (blind confirm untouched
until scoring — confirm retrieval never observed before its run;
three confirm labels were finalized after seeing tune retrieval,
by code re-reading only, never by tuning to outputs): codanna tune 0.32 / confirm 0.48; polybot tune 0.63 /
confirm 0.83; literals 1.0, NL identifiers ≈0 on codanna (F21),
relationals ≈0 (NL can't reach verbs), concepts 0.0 codanna / 0.6–1.0 polybot.

## 4. Revised milestone status

M0 DONE. M1 DONE (harness) / VACUOUS (numbers measured the stub).
M2 DONE (ratchet mechanics, hygiene) / VACUOUS (baselines: controls 1.0
unachievable on real retrieval — must re-derive; accuracy floors 0.0 bind
nothing; latency probe measures the wrong binary). M3 DONE. M4 DONE.
M5 DONE (+ audit fix: symlinks skipped loudly; warning short-circuit
narrowed to files-empty). M6 DONE (bar too lax — see M13). M7 DONE
(OR-flood mechanism F21 is the live caveat). M8 VACUOUS (bar + unbought
decision both void — recompute at §3 numbers). M9 DONE (resolution;
attribution limits per F15). M10 DONE. M11 DONE (ladder) / REDUCED
("0 moves" measured stub). M12 mechanism DONE / calibration VACUOUS
(+ atom fix). M13 DONE-REDUCED (+ cumulative-cost note). M14 DONE
(advisory) / VACUOUS (calibration strength). M15 DONE. M16 mechanism
DONE / calibration VACUOUS. M17 DEFERRED (trivial part vacuous by
construction). M18 DONE-REDUCED. M19 DONE (+ kill-window holds; G7
"identical" was stub-vs-stub — real parity re-proven post-fix only for
changed code paths via unit tests). M20 DONE (+ split-headless proposal).

## 5. Go / no-go for M21+

NO-GO on any milestone that consumes scorecard/battery credibility
(M23/M25 calibration and promotion) until: (a) scorecard re-baselined
on REAL retrieval (currently exit 2); (b) control/content bars
re-derived from measured data; (c) M8 buy-bars re-run at §3 scale with
a decision (page the verify query or bound the store; graph question
reopened, not pre-decided). GO on M21 (fix loop is decoupled by design;
G4/G5 unaffected by retrieval numbers). Forward bars (adopted as gates
for the query-pipeline rework that must precede M23): X = non-negative
macro-nDCG ≥ 0.45 on the monorepo battery (~70% of guidance's 0.6427;
justification: same-league threshold; current 0.194 is demo-grade);
Y = edge precision ≥ 0.9 and recall ≥ 0.8 on a ≥50-edge hand-labeled
set WITH hub names and macro/trait/decorator cases (justification:
below 0.9 impact answers misattribute; below 0.8 they drop truth).
Note: X/Y are set AFTER seeing post-fix numbers (audit sequence broke
pre-registration discipline) — they bind the rework milestone, not this
audit. C++/Java extractors are not a go/no-go item (battery is rs/py).

## 6. Post-audit prune: egui removed from lodestar (project + spec)

- Deleted `src/bin/lodestar/src/graph_view.rs` outright (the whole
  `fluent-egui` composition: staged dialog, plan ordering,
  supervised wave gate); dropped the dep from `src/bin/lodestar/Cargo.toml`.
- `serve_modules`/`serve_call_web` are pure compute plus format now.
  The staged depth validation was redundant with the core cap
  (`GraphError::Depth` names the depth) and the serve-path wave
  gated nothing the pure graph functions could violate — both
  deleted, no replacement. `cargo tree -p lodestar` shows zero
  egui/epaint/emath/eframe entries.
- Roadmap M20 re-specified as machine-contracts-only (no GUI
  toolkit anywhere in the spec; invariants row now bans any paint
  dependency); checklist M20 amended, still checked (contracts
  delivered, surface pruned). F27 split proposal superseded: no
  headless/paint split is needed — lodestar has no graphical
  consumer at all.
- Gates after prune: `make lodestar-test` 190 passed (196 − 6
  deleted view tests, exact delta), lint clean.

## 7. Inference doctrine: OpenAI endpoint only, local paths gated
- Verified: lodestar never called any inference backend (no
  `fluent-llm` use in `src/lodestar`; bin reaches it only transitively
  via `fluent-mcp`, calling none of it). Rule tables (spacy
  lemmatizer/NLP pipeline, no weights) are the only model-adjacent
  code in the path.
- `cargo tree -p lodestar -e normal` shows zero `ort`/`tokenizers`/
  `gguf`/`candle`/`tract` crates; `cargo tree -p lodestar -e features`
  shows no `local-inference` unification.
- `fluent-llm` local modules (`gguf`, `onnx_config`, `onnx_error`,
  `onnx_session`) plus the factory LlamaCpp arm and local
  metadata/bounds/testutil surface now require
  `--features local-inference` (default off); `fluent-router` and
  `fluent-onnx` opt in explicitly (config fail-open preserved, real
  execution still behind their own `onnx` feature). Default
  `cargo check/test/clippy` across `fluent-llm`, `fluent-router`
  (incl. `--tests`), `fluent-onnx`, `fluent-mcp`, `guidance-core`,
  `spacy-rs`, `fluent-knowledge`, `wasm-llm-tools`, `coral-router`
  all green.
- Durable pin: `lodestar-core` `no_local_inference` tests (source
  scan + manifest scan; proven to fire on a planted violation).
  Roadmap: OpenAI-only invariant added (§12), embeddings row
  re-pointed, M24 local design IGNORED, M25 verdict source
  re-pointed to the OpenAI endpoint.

## 8. Re-baselining on real retrieval (preconditions a+b, plus tool gaps found doing it)
- Fresh monorepo index (1607 files, 72s with current binary) +
  `bench run-live` on `lodestar-dev.jsonl`: **n=192, nDCG=0.1940**,
  controls 0/13 — exact reproduction of the audit number with
  current code (not cherry-picked).
- Per-class floors now bound: identifier 0.1640, concept 0.0116,
  relational 0.0253, literal 0.3786, doc-prose 0.0. Scorecard exits
  0 twice on this baseline (flake-guard gate honored).
- Tool gap found and fixed: `--update-baseline` moved metrics but
  left absolute `bounds` frozen, making exit 0 unsatisfiable (old
  controls floor 1.0). Added reason-gated `--update-bounds`
  (metrics untouched, entry carries the reason, replay extended
  with a `bounds_changes` map, serde-defaulted for old files).
- Second tool gap: the latency probe jitters ±8% run to run
  (binary-spawn noise), so an exact ceiling re-trips. The bounds
  update takes the M6 2x band for the latency ceiling plus a
  1.0ms noise tolerance (accuracy/control tolerances stay 0.0 —
  deterministic inputs must reproduce exactly).
- Hand-edit guard: updates on a non-replaying non-empty log now
  refuse with exit 2 (pinned end-to-end: tamper-then-update test);
  legacy empty-history files adopt once with a reason. Scoring
  itself stays read-only (hermetic fixtures hand-write baselines).
- Real baseline file verified to replay under the new schema.
- Precondition status: (a) DONE, (b) DONE, (c) verify paging DONE /
  graph reopened. M23/M25 stay NO-GO pending the rework to
  X≥0.45 / Y≥0.9P-0.8R.
