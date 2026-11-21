# P3 milestone log — incremental-update reliability

## P3a — deletion closure (two genuine gaps, both red-first)

Red probe `deleted_file_drops_rows_sidecar_and_reprocesses_dependents`
(`src/bin/guidance/tests/sync_propagate.rs`) failed first on an empty
affected set. Root cause: the fragment purge (`delete_file`, which also
drops graph rows) runs inside `ingest_workspace_fragments` BEFORE the
caller hydrates the graph — post-purge hydration cannot expand deleted
seeds, so dependents of a deletion silently missed re-processing. Fix
reusing existing infra only: resolve the doomed set's dependents via the
existing `affected_for_sync` BEFORE purging (same file, same traversal),
stash them in the new `FragmentIngestStats.deleted_dependents` field,
and union them into the caller's seed set in `main.rs` (post-purge
closure still expands transitively through surviving nodes).

The same probe then failed on a surviving sidecar. Root cause in the
existing deleter: `remove_sidecars` probed existence with
`with_extension("json")` (`importee.json`) while creation-side naming
appends (`.guidance/src/importee.rs.json`) — the guard never fired for
files with extensions and the directory branch removed nothing. Fixed
the existing deleter (never a second one) to probe the appended shape.

Node rows needed no fix: `sync_from_dir` rebuilds `guidance_nodes`
after regen, verified by the probe's node-row assertion.

Out of scope (observed, unprobed, unchanged): the watch-reconcile path
resolves dependents from a live snapshot rather than the ingest
deleted-set; no probe covers it, so it stays as-is.

## P3b — content-aware clock gate

`staleness.rs` gains the window probe (`in_ambiguity_window`: source
at-or-newer within 1s), the pure tiebreak (`hash_decides_fresh`:
fresh-source sha256 vs stored, `None` fails open), and the orchestrator
(`should_generate_with_stored`: outside the window mtimes rule and the
hash closure never runs — counter-asserted 0 calls; inside, the hash
decides; unreadable fails open). Axis statement in code: the window
measures producer self-doubt (timestamp resolution), the hash measures
task correctness (bytes changed); the threshold gates evidence, never
the conclusion.

Stored evidence reuses the existing `zg_files.content_hash` column (no
JSON schema change — sidecar bytes untouched): the bin fragment path
now records sha256 of the bytes already in hand (free, no extra read),
`GuidanceDb::source_content_hashes` serves last-run hashes in one
listing, and `SyncEngine.with_source_hashes` + `walk_and_gen_async`
(`Some(db_path)` on the sync flow) + the `--file` single path (map
loaded from its `db_path`) consult the shared helper; scan and
watch-full-reconcile keep mtime behavior — no probe covers those paths,
so they stay byte-identical rather than gain uncalibrated heuristics.
No stored evidence anywhere means today's behavior exactly.

Calibration (hermetic `SyncEngine` fixture, all inside the window):
5 touched-but-identical MUST NOT re-process (precision 1.0) and 5
sub-second real edits MUST re-process (recall 1.0); the no-evidence
control arm keeps today's skip, proving the map is the channel.
Unit tests pin the tiebreak (equal/differ/None) and the call budget.

## P3c — invariant in code

Recall-1.0 moved from the milestone log into the
`sync_propagate.rs` header as the enforced statement, plus the deletion
case (fragment rows gone, sidecar gone, node rows gone, dependent
re-processed, leaf quiet).

## Gate

Standard gate 1244/0, workspace clippy clean, `lint-live-ai` clean.
Warm sync (scale, 160 files, `measure.py`): 0.864/0.871/0.896s vs
pre-change-tree A/B 0.875/0.866/0.871s (+0.7%, noise — no regression
attributable; the 0.85 M3 figure is machine-state-specific, current
steady state is ~0.87 both sides). Spot queries hold (S1 → mod_042.rs
#1, S4 → svc_17.ts #1). Zero roadmap IDs in added lines.
