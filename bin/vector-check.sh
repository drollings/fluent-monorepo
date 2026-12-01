#!/usr/bin/env bash
# vector-check — HNSW/error-taxonomy consolidation lint (roadmap M8).
#
# Fails if any deleted re-export shim or second threshold/error source
# regrows anywhere under `src/`, or the raw HNSW graph types escape their
# canonical home:
#   0. `hnsw_rs::` / `DistCosine` outside `vector-search/src/hnsw.rs`.
#   1. `vector_search::math` / `vector_search::error` code paths
#      (prose uses the hyphenated "vector-search" form, which never matches).
#   2. `crate::hnsw::` paths (the deleted `fluent_router::hnsw` shim).
#   3. Fresh `1.0 - d` distance→similarity closures outside the canonical
#      kernel (`fluent_db::vector::{distance_to_similarity[_clamped],
#      scored_hits}` in `src/db/src/vector.rs`, the one allowed home).
#   4. The deleted shim files themselves.
#   5. Threshold/vocabulary definitions outside their single allowed home
#      (canonical `vector-search/src/hnsw.rs`; the old
#      `common-core/src/constants.rs` shim was removed, so any second
#      definition fails; `AdaptiveHnsw` never had a shim).
#   6. A second `From<rusqlite::Error>` impl (single error taxonomy in
#      `src/db/src/error.rs`).
#   7. Any use of the removed `common_core::constants::` HNSW path
#      (the shim is gone, so the grandfather list is empty: new code
#      imports `vector_search::hnsw` directly, and any old-path use fails).
#
# Usage:  bin/vector-check.sh [root]   # exit 0 clean, non-zero on violation
#   `root` overrides the tree to scan (default: repo root) so the checks can
#   be red-teamed against fixture trees without touching the repo.
#
# Wired into `make lint-vector` and CI (it is cheap, fast, and needs no
# compilation — same shape as `bin/live-ai-guard.sh`).

set -uo pipefail

ROOT="${1:-$(dirname "$0")/..}"
cd "$ROOT" || exit 1

FAIL=0
fail() { echo "FAIL: $1"; FAIL=1; }

# ── Check 0: raw HNSW graph types stay in their canonical home ──────────
while IFS= read -r line; do
  fail "${line}: raw HNSW type outside vector-search/src/hnsw.rs (compose HnswIndex / make_hnsw instead)"
done < <(grep -rn "hnsw_rs::\|DistCosine" src --include="*.rs" 2>/dev/null | grep -v "^src/vector-search/src/hnsw\.rs:" || true)

# ── Check 1: no vector-search error shim path ────────────────────────────
# (`vector_search::math` was a shim path and is now the canonical kernel
# home — only the deleted `vector_search::error` path is still forbidden.)
while IFS= read -r line; do
  fail "${line}: vector-search error shim path regrew (use vector_search::vector_store::VectorDbError / fluent_db::error::DbError)"
done < <(grep -rn "vector_search::error" src --include="*.rs" 2>/dev/null || true)

# ── Check 2: no router hnsw shim paths ──────────────────────────────────
while IFS= read -r line; do
  fail "${line}: crate::hnsw:: path regrew outside its home (use vector_search::hnsw::…)"
done < <(grep -rn "crate::hnsw::" src --include="*.rs" 2>/dev/null | grep -v "^src/db/" | grep -v "^src/vector-search/" || true)

# ── Check 3: no fresh distance→similarity closures ──────────────────────
# Forbidden shapes: `1.0 - distance`, `1.0 - dist`, `1.0 - d)`/`,`,
# `1.0 - f64::from(dist)`. The canonical kernel home is exempt — the mapping
# may exist in exactly one place.
while IFS= read -r line; do
  fail "${line}: distance→similarity closure outside the canonical kernel (use distance_to_similarity[_clamped] / scored_hits)"
done < <(grep -rn -E "1\.0 - (distance|dist\b|d\)|d,|f64::from\(dist\)|f32)" src --include="*.rs" 2>/dev/null | grep -v "^src/vector-search/src/math\.rs:" || true)

# ── Check 4: deleted shim files stay deleted ────────────────────────────
# (`vector-search/src/math.rs` was a deleted re-export shim and is now the
# canonical kernel home per the consolidation — it is protected by checks
# 0/3/5 instead of this list.)
for f in src/router/src/hnsw.rs src/vector-search/src/error.rs; do
  if [ -e "$f" ]; then
    fail "$f: deleted re-export shim regrew"
  fi
done

# ── Check 5: single canonical threshold source, shim removed ──────────
# `AdaptiveHnsw` was born in `vector-search` (no shim anywhere): exactly 1
# definition. The moved vocabulary (`MAX_KNN_CANDIDATES`,
# `DEFAULT_HNSW_THRESHOLD`, `HnswParams`) lives only in
# `vector-search/src/hnsw.rs`: exactly 1 definition each, and the old
# `common-core/src/constants.rs` shim is gone, so any second definition —
# including a shim regrowth — fails.
for def in "pub const MAX_KNN_CANDIDATES" "pub const DEFAULT_HNSW_THRESHOLD" "pub struct HnswParams"; do
  total=$(grep -rn -- "$def" src --include="*.rs" 2>/dev/null | wc -l)
  canonical=$(grep -c -- "$def" src/vector-search/src/hnsw.rs 2>/dev/null || true)
  if [ "$total" -ne 1 ] || [ "$canonical" -ne 1 ]; then
    fail "expected \`$def\` once, in vector-search/src/hnsw.rs only, found $total"
  fi
done
count=$(grep -rn -- "pub struct AdaptiveHnsw" src --include="*.rs" 2>/dev/null | wc -l)
if [ "$count" -ne 1 ]; then
  fail "expected exactly 1 definition of \`pub struct AdaptiveHnsw\`, found $count"
fi

# ── Check 6: single rusqlite error taxonomy ─────────────────────────────
impls=$(grep -rn "impl From<rusqlite::Error>" src --include="*.rs" 2>/dev/null || true)
count=$(echo "$impls" | grep -c . || true)
if [ "$count" -ne 1 ]; then
  fail "expected exactly 1 From<rusqlite::Error> impl, found $count"
elif ! echo "$impls" | grep -q "^src/db/src/error\.rs:"; then
  fail "From<rusqlite::Error> impl lives outside src/db/src/error.rs: $impls"
fi

# ── Check 7: the removed HNSW vocabulary path stays gone ────────────────
# The `common-core/src/constants.rs` shim was deleted, so there are no
# grandfathered files anymore: any use of the old path fails. New code
# imports `vector_search::hnsw` directly.
while IFS= read -r line; do
  fail "${line}: removed common_core::constants HNSW path (import vector_search::hnsw directly)"
done < <(grep -rn -E "common_core::constants::(Hnsw|DEFAULT_HNSW_THRESHOLD|MAX_KNN_CANDIDATES)" src --include="*.rs" 2>/dev/null || true)

if [ "$FAIL" -eq 0 ]; then
  echo "ok: raw HNSW types contained; no re-export shims, no second threshold/error source, no fresh distance closures"
fi
exit "$FAIL"
