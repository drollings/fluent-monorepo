#!/usr/bin/env python3
"""Paired zg-vs-guidance benchmark driver. Runs phases via measure.py.

Phase A: fresh index on /tmp/bench-scale (2 reps each; index dirs wiped first)
Phase B: no-op re-index (3 reps each)
Phase C: paired queries, 5 reps each, routes L0 (--rg) and fused (--fuse)
"""
import json
import os
import shutil
import subprocess
import sys

# Single home: see analyze_context.py.
HERE = os.path.dirname(os.path.abspath(__file__))
M = os.path.join(HERE, "measure.py")
OUT = os.path.join(HERE, "results.jsonl")
GUIDE = "/opt/src/rust/monorepo/target/debug/guidance"
FIX = "/tmp/p6ab"
SCALE = "/tmp/bench-scale"


def m(label, cwd, *cmd):
    r = subprocess.run(
        [sys.executable, M, "--out", OUT, "--label", label, "--cwd", cwd,
         "--", *cmd],
        capture_output=True,
        text=True,
    )
    print(r.stdout.strip())
    if r.returncode != 0:
        print("HARNESS FAIL", r.stderr[-500:])


def wipe_scale():
    for d in (".zvec-grep", ".guidance", ".guidance.db"):
        p = os.path.join(SCALE, d)
        if os.path.isdir(p):
            shutil.rmtree(p)
        elif os.path.isfile(p):
            os.remove(p)


def phase_a():
    print("=== Phase A: fresh index (scale corpus) ===")
    for rep in (1, 2):
        wipe_scale()
        m(f"A-zg-fresh-{rep}", SCALE, "zg", "index", ".")
        wipe_scale_keep_zg = False
        # guidance fresh = index + sync (the documented pipeline)
        m(f"A-guide-index-{rep}", SCALE, GUIDE, "index", ".",
          "--workspace", SCALE, "--json-dir", os.path.join(SCALE, ".guidance"))
        m(f"A-guide-sync-{rep}", SCALE, GUIDE, "sync",
          "--workspace", SCALE, "--json-dir", os.path.join(SCALE, ".guidance"),
          "--db", os.path.join(SCALE, ".guidance.db"))
        wipe_scale()


def phase_b():
    print("=== Phase B: no-op re-index (scale corpus, indexes warm) ===")
    # build once, then re-run without wiping
    wipe_scale()
    subprocess.run(["zg", "index", "."], cwd=SCALE, capture_output=True)
    subprocess.run(
        [GUIDE, "index", ".", "--workspace", SCALE,
         "--json-dir", os.path.join(SCALE, ".guidance")],
        cwd=SCALE, capture_output=True,
    )
    subprocess.run(
        [GUIDE, "sync", "--workspace", SCALE,
         "--json-dir", os.path.join(SCALE, ".guidance"),
         "--db", os.path.join(SCALE, ".guidance.db")],
        cwd=SCALE, capture_output=True,
    )
    for rep in (1, 2, 3):
        m(f"B-zg-reindex-{rep}", SCALE, "zg", "index", ".")
        m(f"B-guide-index-{rep}", SCALE, GUIDE, "index", ".",
          "--workspace", SCALE, "--json-dir", os.path.join(SCALE, ".guidance"))
        m(f"B-guide-sync-{rep}", SCALE, GUIDE, "sync",
          "--workspace", SCALE, "--json-dir", os.path.join(SCALE, ".guidance"),
          "--db", os.path.join(SCALE, ".guidance.db"))


QUERIES = [
    # (qid, corpus, cwd, query)
    ("F1", FIX, FIX, "findNeedle1"),
    ("F2", FIX, FIX, "validate_total_3"),
    ("F3", FIX, FIX, "needle"),
    ("F4", FIX, FIX, "functions"),
    ("F5", FIX, FIX, "runners"),
    ("F6a", FIX, FIX, "検索"),
    ("F6b", FIX, FIX, "函数"),
    ("S1", SCALE, SCALE, "scale_needle_042"),
    ("S2", SCALE, SCALE, "scale_shared_token"),
    ("S3", SCALE, SCALE, "box"),
    ("S4", SCALE, SCALE, "tsNeedle_17"),
]


def phase_c(which):
    print(f"=== Phase C ({which}): paired queries x5 ===")
    qs = [q for q in QUERIES if q[0].startswith("F" if which == "fix" else "S")]
    for (qid, corpus, cwd, q) in qs:
        for rep in range(1, 6):
            m(f"C-{qid}-zg-rg-{rep}", cwd, "zg", "query", "--rg", q)
            m(f"C-{qid}-guide-rg-{rep}", cwd, GUIDE, "search", "--rg", q,
              "--workspace", corpus, "--db", os.path.join(corpus, ".guidance.db"))
            m(f"C-{qid}-zg-fuse-{rep}", cwd, "zg", "query", "--fuse", q,
              "--limit", "10")
            m(f"C-{qid}-guide-fuse-{rep}", cwd, GUIDE, "search", q,
              "--fuse", "--limit", "10", "--workspace", corpus,
              "--db", os.path.join(corpus, ".guidance.db"))


if __name__ == "__main__":
    phase = sys.argv[1]
    if os.path.exists(OUT) and phase == "A":
        os.remove(OUT)
    {"A": phase_a, "B": phase_b, "Cfix": lambda: phase_c("fix"),
     "Cscale": lambda: phase_c("scale")}[phase]()
    print("done", phase)
