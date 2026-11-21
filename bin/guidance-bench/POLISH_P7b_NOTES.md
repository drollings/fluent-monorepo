# Polish P7b log — commit-path decision: document the split (no code)

Date: 2026-09-11. Question: `commit_file` (index_pipeline, batch
embedding pipeline) vs `ingest_text_file` (query/ingest, live sync) —
unify behind one extractor call, or record the split?

## Evidence (same 2-file fixture through both paths, same pipeline)

Temporary probe (run once, then deleted — scratch target +
harness entry both removed):

- Path A (`index_workspace` + stub embedder): 3 entities from 2
  files. Extractor chunks: hash fragment ids, `Text{1-4, 5-8}` line
  ranges, code metadata present, per-fragment vectors mandatory,
  lemmas per fragment id.
- Path B (`ingest_text_file`, no embedder): 1 fragment per file.
  Fragment id = file path, `File` whole-file range, no metadata,
  lemmas per file id (24/20 on the fixture).
- Quality cells (fused recall, no embedder, same queries):
  file-sets and rank-1 files AGREE (`alpha→{alpha,beta}`,
  `beta→{beta,alpha}`); hit shapes differ (3 symbol hits vs 2 file
  hits).

## Decision: document, don't unify

- Unifying B into A-shapes means parsing, chunking, and metadata in
  the embedderless sync path: every live L1/L2 row changes id,
  range, metadata, and lemma granularity — all explain matched
  lines/ranges, MCP text, evidence, and entity ids move output bytes
  for zero retrieval gain (cells already agree).
- Unifying A into B-shapes guts chunking/metadata/mandatory vectors
  from the embedding pipeline — destroys its L3 purpose.
- The batch pipeline currently has no production callers (only unit
  tests); the sync path is live. There is no live divergence to fix.
  Removing the dormant writer needs owner approval (shared-crate
  rule) — not taken here.

Pointer comments naming the semantic difference now live on both
functions (`commit_file` ↔ `ingest_text_file`); milestone logs carry
the evidence. No silent divergence: any future unification attempt
must move the matrix and say so.

## Gate

- 41 suites exit 0, clippy clean, lint-live-ai clean (change is
  comments-only).
- Full C-phase matrix (11 × 5 vs `results.m5base.jsonl`): drecall
  0.000, no rank flips, ordered file-sets byte-identical throughout.
