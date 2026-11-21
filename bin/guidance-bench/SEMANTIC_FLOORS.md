# Semantic floors — paraphrase/concept set over the real-code corpus

Corpus: `/tmp/bench-real` (300 source files under `src/`; snapshot of the
workspace's 13 guidance-adjacent crates). Binary: current-tree `guidance`
(fresh `index` + `sync` before the run, same discipline as the M1 runner).
Goldens: `semantic_golden.jsonl` (12 paraphrase/concept queries + 3
out-of-corpus controls, hand-verified relevant-file sets). Runner:
`run_semantic_bench.py` (reuses `measure.py`; 3 reps per query, cold
process, wall + peak tree RSS). Scorer: `analyze_semantic.py`
(relevant-set recall + hit@5 + P@5, file-set-diff style; full relative
paths from the `*Source: path:line*` hit headers — basenames collide on
this corpus, e.g. `capability.rs` x3).

## Floors (`search --fuse`, FTS+lemma; 2026-09-11)

| ID | Query (paraphrase) | Truth | recall | hit@5 | P@5 | wall_med | stable |
|----|--------------------|-------|--------|-------|-----|----------|--------|
| SEM1 | failed operations retried with growing delays | retry.rs, batch.rs | 0.000 | 0 | 0.000 | 0.864s | yes |
| SEM2 | crashing task isolated, siblings keep running | batch.rs | 0.000 | 0 | 0.000 | 0.872s | yes |
| SEM3 | file/db side effects gated by permission tokens | capability.rs x3 | 0.333 | 1 | 0.200 | 0.871s | yes |
| SEM4 | ordered candidate lists merged into one ranking | vector.rs, graph_index.rs | 1.000 | 1 | 0.400 | 0.869s | yes |
| SEM5 | inflected word forms reduced to shared base | index_pipeline.rs, search.rs | 0.000 | 0 | 0.000 | 0.872s | yes |
| SEM6 | build prerequisites ordered, circular rejected | dep_graph.rs, resolver.rs | 1.000 | 1 | 0.200 | 0.871s | yes |
| SEM7 | background queues throttled when downstream slow | flow.rs, pool.rs | 0.500 | 1 | 0.200 | 0.864s | yes |
| SEM8 | spawned tasks never outlive parent | scope.rs | 1.000 | 1 | 0.200 | 0.882s | yes |
| SEM9 | multi-argument target setup readable | target.rs | 0.000 | 0 | 0.000 | 0.869s | yes |
| SEM10 | function/class names pulled into pieces | extractor/code.rs | 1.000 | 1 | 0.200 | 0.868s | yes |
| SEM11 | vector computations remembered by content | index_pipeline.rs, embeddings.rs | 0.500 | 0 | 0.000 | 0.880s | yes |
| SEM12 | multi-step workflows returned to saved marker | checkpointed.rs | 1.000 | 1 | 0.200 | 0.861s | yes |
| SEC1 | quantum entanglement photon polarization | ∅ | PASS-empty | — | — | 0.801s | yes |
| SEC2 | photosynthesis chlorophyll quark nebula | ∅ | PASS-empty | — | — | 0.830s | yes |
| SEC3 | zxqy qwxj vvzk zzzqqq | ∅ | PASS-empty | — | — | 0.811s | yes |

Mean fuse recall 0.528, mean P@5 0.133 (n=12). Every cell stable across
all 3 reps.

## Reading the floors

The set discriminates by construction — that is its purpose. Queries
with full lexical overlap of indexed tokens (SEM4/SEM6/SEM8/SEM10/SEM12)
floor at recall 0.5–1.0; queries whose paraphrase shares no indexed token
with the concept's home file (SEM1/SEM2/SEM5/SEM9) floor at 0.0 under
FTS+lemma. Those zeroes are the headroom a future vector leg (or richer
lemma normalization) must close; they are not regressions. Controls are
token-verified absent from the corpus (`rg` per-token check before
accepting) and all return `No results found.`

## Vector leg

Uncovered in this environment: no embedding backend is configured, so
`search --vector` declines by design (`needs an embedding backend`) and
every `--fuse` run above is the FTS+lemma path. No vector-quality claim
is made off this set. When a backend is present, the runner's
`vector_backend_present` probe records the `--vector` leg beside the
fuse floors under the same scoring rule.

## Truth verification (hand-verified, per query)

Each relevant set was confirmed by `rg` against `/tmp/bench-real/src`
before the run (concept token present in the listed files), and each
control token confirmed absent corpus-wide. Query strings themselves
appear in no indexed file (paraphrase wording, verified by the same
`rg` pass that caught the first-draft `inequality`/`cycle`/`token`
control misses and replaced them).
