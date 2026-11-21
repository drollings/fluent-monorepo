#!/usr/bin/env python3
"""Semantic scoring: relevant-set recall + hit@5 + P@5 in the
analyze_explain.py file-set-diff style.

Parses `guidance search --fuse` stdout `*Source:` path mentions (and the
`Source:` trace lines), both normalized to basenames, then reports
per-query recall + hit@5 + P@5 over the hand-verified relevant sets.
Control queries (empty truth) must return empty (must-NOT-fire).
"""
import json
import os
import re
import statistics
from collections import defaultdict

# Single home: see analyze_context.py (RES stays absolute: historical run
# outputs were not vendored; pass an explicit path for new runs).
HERE = os.path.dirname(os.path.abspath(__file__))
RES = "/tmp/zg_guidance_bench/semantic_results.jsonl"
GOLDEN = os.path.join(HERE, "semantic_golden.jsonl")

FILE_RE = re.compile(
    r"(?:src/|web/|docs/)?([A-Za-z0-9_.\-]+\.(?:rs|ts|md|txt))"
)
SOURCE_RE = re.compile(r"^\*Source:\s*(\S+?):\d+\*", re.MULTILINE)

# Basename collisions are the norm on the real-code corpus
# (capability.rs x3, mod.rs everywhere), so score on full relative
# paths from the `Source:` lines; fall back to basename mentions only
# when no Source line exists (e.g. the `No results found.` state
# yields neither, i.e. empty).


/// yields neither, i.e. empty).
def base(p):
    return os.path.basename(p.strip().lstrip("./"))


def norm(path):
    return path.strip().lstrip("./").rstrip("*")


def expand_truth(relevant):
    return {norm(r) for r in relevant}


def fuse_files(stdout):
    # NOTE: no `No results found.` substring shortcut — that string also
    # occurs inside indexed file contents (CLI goldens assert it), so an
    # early return would zero out genuine hit lists. Empty is derived:
    # no `Source:` lines and no path mentions means no hits.
    sources, seen = [], set()
    for m in SOURCE_RE.findall(stdout):
        p = norm(m)
        if p not in seen:
            seen.add(p)
            sources.append(p)
    if sources:
        return sources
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
    print("SEMANTIC floors (recall / hit@5 / P@5 vs hand-verified relevant sets)")
    print("=" * 84)
    rows = []
    for g in golden:
        truth = expand_truth(g["relevant"])
        labels = [f"S-{g['id']}-fuse-{rep}" for rep in (1, 2, 3)]
        if labels[0] not in by_label:
            print(f"{g['id']:4s} fuse    MISSING")
            continue
        sets = [fuse_files(by_label[l][0]["stdout"]) for l in labels]
        walls = [by_label[l][0]["wall_s"] for l in labels]
        stable = all(s == sets[0] for s in sets)
        got = sets[0]
        if g["kind"] == "control":
            verdict = "PASS-empty" if not got else f"FIRE {got[:5]}"
            print(f"{g['id']:4s} fuse    truth=∅ got_n={len(got):3d} "
                  f"-> {verdict} stable={stable}")
            rows.append((g["id"], None, None, verdict))
            continue
        hit5, recall, p5 = score(got, truth)
        print(f"{g['id']:4s} fuse    |truth|={len(truth):3d} "
              f"|got|={len(got):3d} hit@5={int(hit5)} "
              f"recall={recall:.3f} P@5={p5:.3f} "
              f"wall_med={statistics.median(walls):.3f}s stable={stable}")
        if got:
            print(f"      top3: {got[:3]}")
        rows.append((g["id"], recall, p5, ""))
        # Vector-leg legs, when present, score under the same rule.
        vec_labels = [f"S-{g['id']}-vec-{rep}" for rep in (1, 2, 3)]
        if vec_labels[0] in by_label:
            vsets = [fuse_files(by_label[l][0]["stdout"]) for l in vec_labels]
            vgot = vsets[0]
            vhit5, vrecall, vp5 = score(vgot, truth)
            print(f"{g['id']:4s} vector  |truth|={len(truth):3d} "
                  f"|got|={len(vgot):3d} hit@5={int(vhit5)} "
                  f"recall={vrecall:.3f} P@5={vp5:.3f}")

    scored = [(r, p) for (_, r, p, _) in rows if r is not None]
    if scored:
        print()
        print(f"mean fuse recall={statistics.mean(r for r, _ in scored):.3f} "
              f"mean P@5={statistics.mean(p for _, p in scored):.3f} "
              f"n={len(scored)}")


if __name__ == "__main__":
    main()