#!/usr/bin/env python3
"""M1 scoring: truth-diff file-set scoring in the style of analyze.py.

Parses `guidance explain` table rows (| name | source | score |) and
`guidance search --fuse` stdout path mentions, both normalized to basenames,
then reports per-query relevant-set recall + hit@5 + P@5 for explain (floors)
and fused search (M1c comparison input). Control queries (empty truth) must
return empty (must-NOT-fire).

Special truth markers:
  __ALL_160__   = every rs+ts+md file under the scale corpus (excl. index dirs)
  __ALL_RS_120__ = every src/mod_*.rs under the scale corpus
"""
import json
import os
import re
import statistics
from collections import defaultdict

# Single home: see analyze_context.py (RES stays absolute: historical run
# outputs were not vendored; pass an explicit path for new runs).
HERE = os.path.dirname(os.path.abspath(__file__))
RES = "/tmp/zg_guidance_bench/explain_results.jsonl"
GOLDEN = os.path.join(HERE, "explain_golden.jsonl")
SCALE = "/tmp/bench-scale"


def scale_all_160():
    out = set()
    for root, dirs, files in os.walk(SCALE):
        dirs[:] = [d for d in dirs if d not in (".guidance", ".zvec-grep")]
        for f in files:
            if f.endswith((".rs", ".ts", ".md")):
                out.add(f)
    return out


def scale_all_rs():
    return {f"mod_{i:03}.rs" for i in range(120)}


def expand_truth(relevant):
    out = set()
    for r in relevant:
        if r == "__ALL_160__":
            out |= scale_all_160()
        elif r == "__ALL_RS_120__":
            out |= scale_all_rs()
        else:
            out.add(os.path.basename(r))
    return out


EXPLAIN_ROW = re.compile(r"^\|\s*([^|]+?)\s*\|\s*([^|]+?)\s*\|\s*([\d.]+)\s*\|")
FILE_RE = re.compile(
    r"(?:src/|web/|docs/)?([A-Za-z0-9_.\-]+\.(?:rs|ts|md|txt))"
)


def base(p):
    return os.path.basename(p.strip().lstrip("./"))


def explain_files(stdout):
    seen, out = set(), []
    for line in stdout.splitlines():
        m = EXPLAIN_ROW.match(line.strip())
        if not m:
            continue
        name, source = m.group(1).strip(), m.group(2).strip()
        if name.lower() == "name" or set(name) <= set("- "):
            continue
        b = base(source)
        if b not in seen:
            seen.add(b)
            out.append(b)
    return out


def fuse_files(stdout):
    seen, out = set(), []
    for m in FILE_RE.findall(stdout):
        b = base(m)
        if b not in seen:
            seen.add(b)
            out.append(b)
    return out


def score(got, truth):
    hit5 = bool(set(got[:5]) & truth)
    recall = len(set(got) & truth) / max(1, len(truth))
    p5 = len(set(got[:5]) & truth) / max(1, min(5, len(got)) or 1)
    return hit5, recall, p5


def main():
    recs = [json.loads(l) for l in open(RES)]
    by_label = defaultdict(list)
    for r in recs:
        by_label[r["label"]].append(r)
    golden = [json.loads(l) for l in open(GOLDEN)]

    print("=" * 84)
    print("M1 EXPLAIN floors (recall / hit@5 / P@5 vs hand-verified relevant sets)")
    print("=" * 84)
    rows = []
    for g in golden:
        truth = expand_truth(g["relevant"])
        for route, parse in (("explain", explain_files), ("fuse", fuse_files)):
            labels = [f"E-{g['id']}-{route}-{rep}" for rep in (1, 2, 3)]
            if labels[0] not in by_label:
                print(f"{g['id']:4s} {route:7s} MISSING")
                continue
            sets = [parse(by_label[l][0]["stdout"]) for l in labels]
            walls = [by_label[l][0]["wall_s"] for l in labels]
            stable = all(s == sets[0] for s in sets)
            got = sets[0]
            if g["kind"] == "control":
                verdict = "PASS-empty" if not got else f"FIRE {got[:5]}"
                print(f"{g['id']:4s} {route:7s} truth=∅ got_n={len(got):3d} "
                      f"-> {verdict} stable={stable}")
                rows.append((g["id"], route, None, None, verdict))
                continue
            hit5, recall, p5 = score(got, truth)
            print(f"{g['id']:4s} {route:7s} |truth|={len(truth):3d} "
                  f"|got|={len(got):3d} hit@5={int(hit5)} "
                  f"recall={recall:.3f} P@5={p5:.3f} "
                  f"wall_med={statistics.median(walls):.3f}s stable={stable}")
            if got:
                print(f"      top3: {got[:3]}")
            rows.append((g["id"], route, recall, p5, ""))

    # M1c input: mean recall gap explain vs fuse on non-control queries.
    ex = [r for (i, rt, r, p, v) in rows if rt == "explain" and r is not None]
    fu = [r for (i, rt, r, p, v) in rows if rt == "fuse" and r is not None]
    if ex and fu:
        print()
        print(f"mean recall: explain={statistics.mean(ex):.3f} "
              f"fuse={statistics.mean(fu):.3f} "
              f"gap={statistics.mean(fu)-statistics.mean(ex):+.3f}")


if __name__ == "__main__":
    main()
