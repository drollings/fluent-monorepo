#!/usr/bin/env python3
"""Blast-radius scorer for M5b: per-query fused file-sets + rank-1 file
from guide-fuse runs. Usage: analyze_fused.py <results.jsonl> [label].
Compares against BASELINE env var file when set (movement report)."""
import json
import os
import re
import sys
from collections import defaultdict

FILE_RE = re.compile(r"(?:src/|web/|docs/)?([A-Za-z0-9_.\-]+\.(?:rs|ts|md|txt))")

def files_of(stdout):
    seen, out = set(), []
    for m in FILE_RE.findall(stdout):
        b = os.path.basename(m.strip().lstrip("./"))
        if b not in seen:
            seen.add(b)
            out.append(b)
    return out

TRUTH = {
    "F1": {"svc_1.ts"}, "F2": {"mod_3.rs"},
    "F3": {"overview.md", "svc_1.ts", "svc_2.ts", "svc_3.ts",
           "svc_4.ts", "svc_5.ts", "svc_6.ts"},
    "F4": {f"svc_{i}.ts" for i in (1, 2, 3, 4, 5, 6)},
    "F5": {"overview.md"}, "F6a": {"cjk_ja.txt"}, "F6b": {"cjk_zh.txt"},
    "S1": {"mod_042.rs"},
    "S2": ({f"mod_{i:03}.rs" for i in range(120)}
           | {f"svc_{i:02}.ts" for i in range(30)}
           | {f"note_{i:02}.md" for i in range(10)}),
    "S3": {f"mod_{i:03}.rs" for i in range(120)},
    "S4": {"svc_17.ts"},
}

def load(path):
    recs = [json.loads(l) for l in open(path)]
    by = defaultdict(list)
    for r in recs:
        by[r["label"]].append(r)
    out = {}
    for q in TRUTH:
        reps = [f"C-{q}-guide-fuse-{i}" for i in range(1, 6)]
        if reps[0] not in by:
            continue
        sets = [files_of(by[l][0]["stdout"]) for l in reps]
        stable = all(s == sets[0] for s in sets)
        got = sets[0]
        truth = TRUTH[q]
        recall = len(set(got) & truth) / len(truth)
        hit1 = got[0] if got else None
        out[q] = (recall, hit1, len(got), stable)
    return out

def main():
    path, tag = sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else ""
    cur = load(path)
    print(f"=== fused cells {tag or path} ===")
    for q, (recall, hit1, n, stable) in sorted(cur.items()):
        print(f"{q:4s} recall={recall:.3f} rank1={hit1} n={n} stable={stable}")
    base = os.environ.get("BASELINE")
    if base:
        prev = load(base)
        print("=== movement vs baseline ===")
        for q in sorted(set(cur) | set(prev)):
            c, p = cur.get(q), prev.get(q)
            if c is None or p is None:
                print(f"{q:4s} MISSING one side"); continue
            rmove = c[0] - p[0]
            flip = "" if c[1] == p[1] else f" RANK1 {p[1]} -> {c[1]}"
            nmove = "" if c[2] == p[2] else f" n {p[2]}->{c[2]}"
            mark = " " if rmove == 0 and not flip else ("+" if rmove > 0 else "-")
            print(f"{q:4s} [{mark}] drecall={rmove:+.3f}{flip}{nmove}")

if __name__ == "__main__":
    main()
