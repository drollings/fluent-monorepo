# P2 milestone log — one recall assembly, one test-helper module

## P2a — `run_search` Fuse path onto the shared assembly

Duplication removed: the Fuse recall assembly (index open + error
strings, config embedder, storage, lemma pipeline, `run_recall`) lived
in both `run_search` and `fused_hits` (`src/bin/guidance/src/search.rs`).
Both now enter `recall_on_index`; plan construction, rendering, the
empty state, and every error string are verbatim with the caller, and
both signatures are unchanged. Single-route (Fts/Vector) wiring
intentionally untouched.

Guard: `fuse_search_output_is_byte_stable` (hermetic 2-file fixture DB,
golden string recorded pre-refactor, green 3× across distinct tempdirs).

## P2b — shared e2e scaffold

`src/bin/guidance/tests/common.rs` (wired via `#[path]`) owns
`guidance_bin`, `run`, `stdout`, `workspace` (lib.rs anchor seed),
`sync(dir, db_name, verbose)` (index-then-sync). `cli_e2e`,
`sync_propagate`, `explain_cli` deleted their copies with identical
subprocess sequences (explain keeps `.explain.db`, propagate keeps
`.sync.db` + verbose arm; propagate's `fixture`/`regenerated` stay
local). Each target green individually (4+2+3), zero warnings.

## Gate

C-phase re-meter (`m5_fused.py`, 11 queries × 5) byte-identical to
`results.m5base.jsonl` on file-sets AND rank-1 — zero movement on all
11 cells, pre- and post-refactor (`results.p2pre.jsonl`,
`results.p2post.jsonl`). Standard gate 1234/0, workspace clippy clean,
`lint-live-ai` clean, zero roadmap IDs in added lines.
