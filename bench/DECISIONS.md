# DECISIONS — structured iteration log (v5 §11.3 step 8)

Format per entry: hypothesis → stack_spec → run_id → error-bucket delta → Pareto verdict → action.

## 0001 — seed: most-likely-optimal stack

- hypothesis: Tranche-A winner = Arch1 (sqlite-plus-hardened) + Arch5 LOD pointers-first + Arch3 frame layer + calibrated gate/dedup + scaled scope prior; Arch2 mmap deferred per ALT-5; Arch4 ColBERT deferred to Tranche B.
- stack_spec: `bench/stacks/default.json`
- run_id: (pending — run `cargo xtask bench run --stack bench/stacks/default.json --split tune`)
- error-bucket delta: (pending)
- Pareto verdict: (pending)
- action: scaffold landed; awaiting vertical-slice run.

## 0002 — vertical slice: harness loop proven end to end (hermetic)

- hypothesis: the bench loop steers before any retrieval upgrade lands.
- stack_spec: `bench/stacks/{baseline-legacy,grep-read,default}.json` (all validate: 21 seams)
- run_id: `default-hermetic-monorepo-tune`, `grep-read-hermetic-monorepo-tune`,
  `baseline-legacy-hermetic-monorepo-tune` (n=5 seed goldens; retrieval via
  ripgrep proxy: raw order vs symbol-aware rerank)
- error-bucket delta: none yet — seed n=5 underpowered by design (MDE gate
  blocks ranking); proxy ndcg=0.5000 both arms, delta +0.0000, P(B>A)≈0.52.
- Pareto verdict: 3-way tie on the toy slice; loop (run→matrix→leaderboard→
  pareto→compare→verify-equiv→ablate→diagnose) verified byte-working.
- action: scale goldens to ≥50/class audited labels (Tranche A item 1), then
  wire per-stack retrieval producers; keep `default.json` as the Tranche-A
  favorite (Arch1+LOD+frames, Arch2 gated per ALT-5).
