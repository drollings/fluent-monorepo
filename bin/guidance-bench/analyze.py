#!/usr/bin/env python3
"""Analyze results.jsonl: speed (median wall), memory (median peak RSS),
quality (file-level hit@5 / recall / P@5 vs rg ground truth)."""
import json
import re
import statistics
from collections import defaultdict

RES = "/tmp/zg_guidance_bench/results.jsonl"
FIX = "/tmp/p6ab"
SCALE = "/tmp/bench-scale"

recs = [json.loads(l) for l in open(RES)]
by_label = defaultdict(list)
for r in recs:
    by_label[r["label"]].append(r)

FILE_RE = re.compile(r"((?:src|web|docs)/[A-Za-z0-9_.\-/]+\.(?:rs|ts|md|txt))")


def files_of(stdout):
    seen, out = set(), []
    for m in FILE_RE.findall(stdout):
        m = m.lstrip("./")
        if m not in seen:
            seen.add(m)
            out.append(m)
    return out


SVC = [f"web/svc_{i}.ts" for i in (1, 2, 3, 4, 5, 6)]
TRUTH = {
    "F1": {"web/svc_1.ts"},
    "F2": {"src/mod_3.rs"},
    "F3": {"docs/overview.md", *SVC},
    "F4": set(SVC),          # morphological truth (lemma function)
    "F5": {"docs/overview.md"},  # morphological truth (lemma runner)
    "F6a": {"docs/cjk_ja.txt"},
    "F6b": {"docs/cjk_zh.txt"},
    "S1": {"src/mod_042.rs"},
    "S2": ({f"src/mod_{i:03}.rs" for i in range(120)}
           | {f"web/svc_{i:02}.ts" for i in range(30)}
           | {f"docs/note_{i:02}.md" for i in range(10)}),
    "S3": {f"src/mod_{i:03}.rs" for i in range(120)},
    "S4": {"web/svc_17.ts"},
}
# L0 is literal: F4/F5 literal truth is empty (no file contains those strings)
LITERAL_EMPTY = {"F4", "F5"}


def med(xs):
    return statistics.median(xs)


print("=" * 78)
print("SPEED: median wall seconds over reps (fresh=2 reps, reindex=3, queries=5)")
print("=" * 78)
groups = defaultdict(list)
for label, rs in by_label.items():
    parts = label.rsplit("-", 1)
    key = parts[0] if len(parts) > 1 and parts[-1].isdigit() else label
    groups[key].extend(rs)
for key in sorted(groups):
    walls = [r["wall_s"] for r in groups[key]]
    peaks = [r["peak_tree_rss_kb"] / 1024 for r in groups[key]]
    print(f"{key:28s} wall med={med(walls):8.3f}s "
          f"(min {min(walls):.3f} max {max(walls):.3f}) "
          f"peakRSS med={med(peaks):8.1f}MiB n={len(walls)}")

# combined guidance fresh / reindex (index+sync pairs per rep)
print()
print("-- combined guidance index+sync per rep --")
for prefix, reps in (("A-guide", (1, 2)), ("B-guide", (1, 2, 3))):
    for rep in reps:
        if prefix == "A-guide":
            ix = by_label[f"A-guide-index-{rep}"][0]
            sy = by_label[f"A-guide-sync-{rep}"][0]
        else:
            ix = by_label[f"B-guide-index-{rep}"][0]
            sy = by_label[f"B-guide-sync-{rep}"][0]
        print(f"{prefix} rep{rep}: wall total={ix['wall_s']+sy['wall_s']:.3f}s "
              f"(index {ix['wall_s']:.3f} + sync {sy['wall_s']:.3f}) "
              f"peak max={max(ix['peak_tree_rss_kb'], sy['peak_tree_rss_kb'])/1024:.1f}MiB")

print()
print("=" * 78)
print("QUALITY: file-level scores vs rg ground truth (rep 1 output shown,")
print("stability = same file-set across all 5 reps?)")
print("=" * 78)
for qid in ["F1", "F2", "F3", "F4", "F5", "F6a", "F6b", "S1", "S2", "S3", "S4"]:
    truth = TRUTH[qid]
    for tool in ("zg", "guide"):
        for route in ("rg", "fuse"):
            labels = [f"C-{qid}-{tool}-{route}-{rep}" for rep in range(1, 6)]
            if labels[0] not in by_label:
                continue
            sets = [files_of(by_label[l][0]["stdout"]) for l in labels]
            stable = all(s == sets[0] for s in sets)
            got = sets[0]
            top5 = got[:5]
            if route == "rg" and qid in LITERAL_EMPTY:
                verdict = "correct-empty" if not got else f"WRONG non-empty {got}"
                print(f"{qid:4s} {tool:5s} {route:4s} truth=∅(literal) got={got} "
                      f"-> {verdict} stable={stable}")
                continue
            hit5 = bool(set(top5) & truth)
            recall = len(set(got) & truth) / len(truth)
            p5 = len(set(top5) & truth) / max(1, len(top5))
            print(f"{qid:4s} {tool:5s} {route:4s} |truth|={len(truth):3d} "
                  f"|got|={len(got):3d} hit@5={int(hit5)} "
                  f"recall={recall:.3f} P@5={p5:.3f} stable={stable}")
            if qid in ("F1", "F2", "S1", "S4", "F6a", "F6b") and got:
                print(f"      first hits: {got[:3]}")
