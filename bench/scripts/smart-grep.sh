#!/usr/bin/env bash
# frozen smart-grep baseline v1 (PROMPT §7.6(2), H-33).
#
# Deterministic multi-step literal strategy, no index, no models:
#   step 1: exact fixed-string file list            (+1 turn)
#   step 2: identifier-variant union (camel/snake/case tokens, hit-count rank) (+1 turn)
#   step 3: targeted reads of top-3 files           (+1 turn per file, cap 3)
# Turns-to-answer = rg invocations + files read. Output is
# run-live-compatible retrieval JSONL: {"id","ranked_paths"}.
# Determinism: LC_ALL=C, sorted unions, relative paths. A/A must be
# byte-identical. Eval paths (doc/guidance/eval) are excluded by gate.
set -euo pipefail
export LC_ALL=C

WORKSPACE="${1:?usage: smart-grep.sh WORKSPACE GOLDENS OUT.jsonl}"
GOLDENS="$2"
OUT="$3"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
: > "$OUT"
# Measurement files are never searchable (gaming guard): goldens,
# corpora, fixtures, eval paths, and index state. Slash-anchored so
# `guidance-bench` (real code) never matches the `bench/` exclusion.
EXCLUDE=(/bench/ /doc/guidance/eval/ /src/guidance/corpora/ /src/guidance/fixture_graph/ /src/guidance/fixture_read/ /.guidance/ /.guidance-context/)

while IFS= read -r line; do
  [ -n "$line" ] || continue
  id="$(printf '%s' "$line" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')"
  query="$(printf '%s' "$line" | python3 -c 'import json,sys; print(json.load(sys.stdin)["query"])')"
  split="$(printf '%s' "$line" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("split","tune"))')"
  [ "$split" = "tune" ] || continue
  turns=0

  # step 1: exact (hit-count ranked, deterministic)
  turns=$((turns+1))
  for x in "${EXCLUDE[@]}"; do echo "$x"; done > "$tmp/excl.txt"
  (rg -lF --no-messages -- "$query" "$WORKSPACE" 2>/dev/null || true) \
    | grep -vF -f "$tmp/excl.txt" | sort -u > "$tmp/exact.txt" || true
  if [ -s "$tmp/exact.txt" ]; then
    while IFS= read -r f; do
      c="$(rg -cF --no-messages -- "$query" "$f" 2>/dev/null | awk -F: '{s+=$NF} END {print s+0}')"
      printf '%s %s\n' "$c" "$f"
    done < "$tmp/exact.txt" | sort -k1,1nr -k2,2 | awk '{print $2}' > "$tmp/exact_ranked.txt"
    mv "$tmp/exact_ranked.txt" "$tmp/exact.txt"
  fi

  # step 2: identifier variants (only if exact is empty). Best-
  # effort union, hit-count ranked. No abstention mechanism by
  # design: the baseline returns what matches, even junk — the
  # scorer's control_abstained flag records the difference.
  if [ ! -s "$tmp/exact.txt" ]; then
    turns=$((turns+1))
    printf '%s' "$query" \
      | python3 -c '
import sys,re
q=sys.stdin.read()
toks=re.split(r"[^0-9A-Za-z]+",q)
out=set()
for t in toks:
    if len(t)<3: continue
    out.add(t)
    out.add(t.lower())
    parts=re.findall(r"[A-Z]?[a-z0-9]+|[A-Z]+(?![a-z])",t)
    out.update(p for p in parts if len(p)>=3)
    out.update(p.lower() for p in parts if len(p)>=3)
print("\n".join(sorted(out)))' > "$tmp/variants.txt"
    : > "$tmp/union.txt"
    while IFS= read -r v; do
      [ -n "$v" ] || continue
      rg -lFw --no-messages -- "$v" "$WORKSPACE" 2>/dev/null || true
    done < "$tmp/variants.txt" | grep -vF -f "$tmp/excl.txt" | sort | uniq -c \
      | sort -k1,1nr -k2,2 | awk '{print $2}' > "$tmp/union.txt" || true
  else
    cp "$tmp/exact.txt" "$tmp/union.txt"
  fi

  # step 3: targeted reads (turn accounting only; ranking already file-level)
  reads="$(head -3 "$tmp/union.txt" | wc -l)"
  turns=$((turns+reads))
  # token accounting (same chars/4 denominator as the harness):
  # bytes actually read across the top-3 files. Deterministic
  # (LC_ALL=C, sorted input); informational only, never ranked.
  toks=0
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    # rg prints the paths it was given (absolute when $WORKSPACE
    # is); prefer the path verbatim, fall back to workspace join.
    if [ -f "$f" ]; then target="$f"; else target="$WORKSPACE/$f"; fi
    b="$(wc -c < "$target" 2>/dev/null || echo 0)"
    toks=$((toks + b / 4))
  done < <(head -3 "$tmp/union.txt")
  echo "tokens $id $toks" >> "$tmp/turns.txt"

  # workspace-relative ranked paths, top 10 (schema-pure: id + ranked_paths)
  python3 - "$tmp/union.txt" "$WORKSPACE" "$id" <<'EOF' >> "$OUT"
import json,sys,os
union,ws,gid=sys.argv[1:4]
paths=[]
for l in open(union):
    p=l.strip()
    if not p: continue
    try: paths.append(os.path.relpath(p,ws))
    except ValueError: paths.append(p)
print(json.dumps({"id":gid,"ranked_paths":paths[:10]}))
EOF
  # record turns alongside (sidecar keeps retrieval schema pure)
  echo "turns $id $turns" >> "$tmp/turns.txt"
done < "$GOLDENS"
cat "$tmp/turns.txt" >&2
